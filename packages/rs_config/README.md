# rs_config

The API of the Rust crate `config` 0.14, for programs made by `shibac import`: defaults, files,
the environment and overrides become one tree, which is read as a type.

```shiba
use rs_config::{Config, Environment, File}

#[derive(Deserialize)]
struct Settings { host: String, port: u16 }

fn main() {
    let config = Config::builder()
        .set_default("port", 8080).unwrap()
        .add_source(File::with_name("settings").required(false))
        // APP_PORT=9000
        .add_source(Environment::with_prefix("APP"))
        .build().unwrap()
    let settings: Settings = config.try_deserialize().unwrap()
    println("{}:{}", settings.host, settings.port)
}
```

Files are TOML, JSON, YAML and INI. As in Rust, keys are in lower case, and a text is read as
the number, the switch (`yes`, `off`) or the name of a variant that the type wants.

Differences from Rust:

- YAML is what [`yaml`](../yaml/README.md) reads: no anchors, tags, block texts, flow maps with
  members, `---` or texts over several lines. `0x1F` and `inf` are texts, and `True` is a switch.
- TOML also takes what TOML 1.1 adds, such as `\e` and a line break in an inline table.
- The error of a file that cannot be parsed has the words of the parser here. The key of an
  error inside an array or a map ends at the array or map.
- There are no `i128` and `u128` fields in a type. `get::<Value>` gives a number above
  `i64::MAX` as a float or a text; `get_int` and `get_string` are exact.
- A variant without a value is a text, not a table such as `{ Unit = 1 }`, and the number keys of
  a map are written as numbers. The words of an error about an enum differ.
- `Environment` has no `convert_case`.

Left out: `T::deserialize(config)` (use `try_deserialize`), a `Vec` of boxed sources as a source,
the fields of `FileSourceResult`, RON, JSON5, `AsyncSource`, `BuilderState` other than `DefaultState`, and the
deprecated `Config::merge`, `set` and `set_default`.
