# cli

Command-line parsing from one table. It accepts the same input as clap 4 and
prints the same errors. Help and shell completions come from the same table.

```toml
[dependencies]
cli = "0.1"
```

```shiba
use cli::BASE
use cli::Flag
use cli::Kind
use cli::SPEC_BASE
use cli::Spec

static SPEC: Spec = Spec {
    name: "greet",
    version: "0.1.0",
    about: "Greet people",
    flags: &[
        Flag { id: "name", long: "name", short: "n", kind: Kind::Str, env: "GREET_NAME", default: Some("world"), help: "Who to greet.", ..BASE },
        Flag { id: "times", long: "times", kind: Kind::Uint, min: 1, max: 10, default: Some("1"), help: "How often.", ..BASE },
        Flag { id: "loud", long: "loud", short: "l", help: "Shout.", ..BASE },
    ],
    ..SPEC_BASE
}

fn main() {
    let m = match cli::from_env(&SPEC) {
        Ok(m) => m
        Err(e) => {
            if e.is_success() {
                print("{}", e.message)
            } else {
                eprint("{}", e.message)
            }
            std::process::exit(e.exit_code)
        }
    }
    let name = m.value("name").unwrap()
    for _ in 0..m.value_u64("times").unwrap() {
        println("hello {name}{}", if m.flag("loud") { "!" } else { "" })
    }
}
```

## Functions

| item | what it does |
|---|---|
| `from_env(&spec) -> Result<Matches, UsageError>` | parses the program's own arguments |
| `parse(&args, &spec)` | parses `args`, without the program name |
| `parse_with_env(&args, &spec, &[(name, value)])` | the same, with a given environment |
| `help(&spec, width)`, `help_short(&spec, width)`, `usage(&spec)` | the text of `--help`, `-h` and the usage line; width 0 means no wrapping |
| `completions(&spec, shell) -> Option<String>` | a script for `Shell::Bash`, `Zsh`, `Fish`, `Elvish` or `PowerShell` |
| `Spec::validate()` | checks the names in the table; `completions` returns `None` if it fails |

## Results

| `Matches` method | what it returns |
|---|---|
| `flag(id)` | whether a `Bool` flag was set |
| `value(id)`, `values(id)` | the last value, or all values |
| `value_i64`, `value_u64`, `value_f64`, `value_as::<T>` | the last value, converted |
| `count(id)` | how many times it was given |
| `contains(id)` | whether it has a value, including a default |
| `source(id)` | `CommandLine`, `Env` or `Default` |

The command line wins over the environment, and the environment wins over the
default. A `Bool` flag from the environment is off for `0`, `false`, `f`, `no`,
`n` and `off`.

`UsageError` has `kind`, `message` and `exit_code`. The exit code is 2, or 0
for help and version. `UsageError::invalid_value(&spec, id, value, reason)`
makes an error of your own in the same style.

## The table

Start each `Flag` from `BASE` and the `Spec` from `SPEC_BASE`. A flag without
`long` and `short` is a positional argument.

| field of `Flag` | meaning |
|---|---|
| `id`, `long`, `short`, `aliases`, `visible_aliases` | names |
| `kind` | `Bool`, `Count`, `Str`, `Int`, `Uint` or `Float` |
| `help`, `long_help`, `value_name`, `hide` | help text |
| `env`, `default`, `required` | where the value comes from |
| `optional`, `missing` | the value may be left out, and what it is then |
| `many`, `delim` | takes several values; splits them at `delim` |
| `min`, `max`, `lo`, `hi`, `values`, `parser` | limits for whole numbers and floats, allowed values, and your own check |
| `requires`, `conflicts` | ids of other flags or groups |
| `allow_hyphen`, `allow_negative` | accept values such as `-x` or `-1` |

`Spec` also has `long_about`, `groups` (`Group { id, args, multiple,
required }`), `trailing_var_arg`, `negative_numbers` and `exit_code`. `--help`
and `--version` are built in.

## Limits

- No subcommands, global flags, `overrides_with`, `required_if`,
  `required_unless`, or more than one value after a flag.
- No short aliases, no case-insensitive values, no shortened long flags.
- Help puts the text of each flag on its own line, where clap uses a column.

The tests compare with output saved from clap 4.6. `tools/clapref` writes that
output.

This package contains ported code. See [NOTICE](NOTICE).
