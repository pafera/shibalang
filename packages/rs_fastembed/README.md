# rs_fastembed

Text embeddings with ONNX models, with the API of the Rust crate `fastembed` 5.17.

**ONNX Runtime 1.17 or newer has to be installed.** The crate brings it along, and this package
does not: get it from <https://github.com/microsoft/onnxruntime/releases>. It is looked for

1. at the path in `ORT_DYLIB_PATH`; a relative one is tried beside the program, then in the
   current folder,
2. beside the program, as `onnxruntime.dll`, `libonnxruntime.dylib` or `libonnxruntime.so`,
3. on Linux where the system looks for libraries, on macOS in `/opt/homebrew/lib` and
   `/usr/local/lib`.

Without it `TextEmbedding::try_new` returns an error that says so, before it downloads anything.
Linux needs glibc 2.34 or newer.

```shiba
use rs_fastembed::EmbeddingModel
use rs_fastembed::TextEmbedding
use rs_fastembed::TextInitOptions

fn main() {
    let options = TextInitOptions::new(EmbeddingModel::AllMiniLML6V2)
        .with_show_download_progress(false)
    match TextEmbedding::try_new(options) {
        Ok(mut model) => {
            let found = model.embed(vec!["Hello, world!", "Good morning"], None).unwrap()
            println("{} vectors of {}", found.len(), found[0].len())
        }
        Err(why) => println("no model: {why}")
    }
}
```

## Models

`EmbeddingModel` has all 46 names of the crate, and `list_supported_models` lists them. Only a
model with a WordPiece tokenizer like BERT's works. `AllMiniLML6V2` and the default,
`BGESmallENV15`, are tested. With any other tokenizer `try_new` returns an error that names the
model and the part that is not supported.

Compared with the crate, with ONNX Runtime 1.32 on Windows: the tokens of every character and of
20,000 random texts are the same, and so is every bit of the vectors of 308 texts with both
models.

## Where models are kept

As in the crate: in `HF_HOME` if it is set, else in the `cache_dir` of the options, whose
default is `FASTEMBED_CACHE_DIR` or `.fastembed_cache` in the current folder. The layout is that
of `hf-hub`, so both can share a folder. Files that are there are only read: nothing is
downloaded and nothing written. A missing file comes from `HF_ENDPOINT`, by default
`https://huggingface.co`. An error names the file and the folder.

## Differences from Rust

- `get_model_info` returns a `ModelInfo` and not a reference to one, and the `description` of a
  model is its name and size.
- Fields of `TextInitOptions` can be set in a literal.
- Without `with_intra_threads` the runtime chooses the number of threads; the crate takes one for
  each processor.
- A download that breaks off starts anew. A file gets its final name only when it has the size
  that the server told, and a large one the SHA-256 too. Processes that want one model at the
  same time wait for each other.
- `special_tokens_map.json` cannot change a token that `tokenizer.json` has. In the crate it can
  if that token is not marked as special.
- No access token is sent: the crate sends the one that `huggingface-cli login` stores.
- `TextEmbedding` has no public field `tokenizer`.

Left out: image, sparse and reranking models, models of your own
(`try_new_from_user_defined`), `transform`, execution providers, `ModelTrait` and `similarity`.
