# sherpa

Speech recognition on recorded audio, through the sherpa-onnx library.

```toml
[dependencies]
sherpa = "0.1"
```

```shiba
use sherpa::OfflineRecognizer
use sherpa::TransducerConfig
use std::path::Path
use std::path::PathBuf

fn main() {
    sherpa::load(Path::new("lib/libsherpa-onnx-c-api.dylib"), "2.0.4").unwrap()
    let recognizer = OfflineRecognizer::transducer(&TransducerConfig {
        encoder: PathBuf::from("model/encoder.onnx"),
        decoder: PathBuf::from("model/decoder.onnx"),
        joiner: PathBuf::from("model/joiner.onnx"),
        tokens: PathBuf::from("model/tokens.txt"),
        model_type: "nemo_transducer".to_string(),
        num_threads: 4,
    }).unwrap()
    let samples: Vec<f32> = vec![0.0; 16000]
    let result = recognizer.decode(16000, &samples).unwrap()
    println("{}", result.text)
}
```

| item | what it does |
|---|---|
| `load(path, version) -> Result<(), SherpaError>` | loads the library and checks its version; call it first |
| `OfflineRecognizer::transducer(&config)` | loads a model |
| `decode(rate, &samples) -> Result<Recognition, SherpaError>` | recognises mono samples |
| `Recognition { text, tokens }` | the text, and each token with its start and length in seconds |
| `words(&recognition) -> Vec<(String, f32, f32)>` | words with their start and end times |

`tokens` is empty if the model gives no times.

## Limits

- `rate` is 8000 to 192000 Hz. A few unusual rates in that range are refused.
- Less than 10 ms of sound gives empty text.
- You can move a recognizer to another thread. To share one, put it in a
  `Mutex`.

## Native libraries

You need `libsherpa-onnx-c-api` version 2.0.4 with `libonnxruntime` next to it,
and a model. They are loaded when the program runs, not needed to build it.
Other versions are refused, because the C structures change between releases.

## Development

To run the tests that need the library and a model:

    SHERPA_LIB=<library> SHERPA_MODEL=<model folder> shibac test --ignored

The C header comes from sherpa-onnx. See [NOTICE](NOTICE).
