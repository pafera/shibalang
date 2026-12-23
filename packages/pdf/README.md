# pdf

Reads PDF files in pure shiba: objects, pages, streams and text. It is a port of
the reading part of the Rust crate lopdf 0.42 and of the text extraction in
pdf-extract 0.12.

```toml
[dependencies]
pdf = "0.1"
```

```shiba
fn main() {
    let bytes = std::fs::read("paper.pdf").unwrap()
    match pdf::extract_text_by_pages(&bytes) {
        Ok(pages) => {
            for page in pages {
                println("{page}")
            }
        }
        Err(why) => println("cannot read it: {why}")
    }
}
```

| item | what it does |
|---|---|
| `extract_text_by_pages(&[u8]) -> Result<Vec<String>, ExtractError>` | the text of each page |
| `extract_text_by_pages_with_cancel(&[u8], &cancelled)` | the same; stops when `cancelled()` returns `true` |
| `Document::load_mem(&[u8]) -> Result<Document, Error>` | reads a whole file |
| `get_pages()` | page numbers and their object ids |
| `get_page_content(id)`, `get_page_fonts(id)`, `get_page_resources(id)` | parts of a page |
| `get_object(id)`, `get_dictionary(id)`, `catalog()` | look up objects |
| `is_encrypted()`, `was_encrypted()` | whether the file is still encrypted, or was when loaded |
| `decrypt()`, `decrypt_raw(password)` | decrypt with an empty password or the given bytes |
| `Content::decode(&[u8]) -> Result<Content, Error>` | the drawing operations of a page |
| `Stream::decompressed_content()` | the data of a stream after its filters |
| `Object`, `Dictionary`, `Stream` | the PDF data types |

`ExtractError::Unsupported` means the text code cannot handle something in the
file. `ExtractError::Output` holds an error from reading the file.

The filters are Flate, LZW and ASCII85, with PNG predictors. Encrypted files
with an empty user password open by themselves (RC4, AES-128 and AES-256).

## Limits

- Read only. Images and other filters are not decoded.
- Scanned pages have no text.
- Damaged files return `Err`; they never panic.

These limits protect against hostile files. The Rust crates do not have them.

| what | limit |
|---|---|
| one decoded stream | 512 MiB |
| linked cross-reference sections | 4096 |
| indirect stream lengths | 64 steps |
| nested form objects | 64 |
| operations on one page | 2^22 |
| work for one page, and for one call | 2^26 and 2^30 units; about one unit for each byte or operation |

Glyph names come from the Adobe Glyph List and other lists with a compatible
licence. About 225 names in the Rust crates' list, mostly of TeX maths fonts,
are missing. A font that uses one without a `ToUnicode` map loses that character.

## Development

The files in `fixtures/` come from the real crates. The programs in `tools/`
write them, and also write `src/tables.shiba` and `src/cff_tables.shiba`. Copy a
program and its manifest to an empty folder, rename the manifest to
`Cargo.toml`, and run for example:

    cargo run --release --bin gen_pdf -- <path to packages/pdf>

`SHIBA_FUZZ_ROUNDS=20000` makes the test with damaged encrypted files run
longer.

This package is a port. See [NOTICE](NOTICE).
