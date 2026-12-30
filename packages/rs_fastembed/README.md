# rs_fastembed

Text embeddings with ONNX models, with the API of the Rust crate `fastembed` 5.17.

**It cannot run a model yet.** The tokenizer, the download of models, the cache and the API are
here, but the link to ONNX Runtime is not: `TextEmbedding::try_new` always returns an error,
before it downloads anything. So the vectors have not been compared with the crate's, and
`shibac import` does not use this package.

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
model with a WordPiece tokenizer like BERT's is meant to work, such as `AllMiniLML6V2` and the
default, `BGESmallENV15`. With any other tokenizer `try_new` returns an error that names the
model and the part that is not supported.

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
- The character classes of the tokenizer are those of Unicode 15.0. The crate's come from
  another version, so a few rare characters may be cut in another way.
- A download that breaks off starts anew. The file that is there under its final name is always
  whole, and for a large one its SHA-256 is checked.
- `special_tokens_map.json` cannot change a token that `tokenizer.json` has.

Left out: image, sparse and reranking models, models of your own
(`try_new_from_user_defined`), `transform`, execution providers, `ModelTrait` and `similarity`.
