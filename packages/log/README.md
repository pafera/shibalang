# log

Logging with levels, to standard output or any `io::Write`.

```toml
[dependencies]
log = "0.1"
```

```shiba
use log::Level
use log::Logger

fn main() {
    let mut logger = Logger::new(Level::Info)
    logger.set_target("server")
    logger.debug("hidden")      // below Info, so not written
    logger.info("listening")    // 2026-01-31T09:37:00Z [INFO] server: listening
}
```

| item | what it does |
|---|---|
| `Level` | `Debug < Info < Warn < Error` |
| `Level::parse(&str) -> Option<Level>` | `debug`, `info`, `warn`, `warning` or `error`, in any case |
| `Logger::new(level)` | writes to standard output |
| `Logger::with_sink(level, Box<dyn Write>)` | writes to your own writer |
| `debug`, `info`, `warn`, `error`, `log(level, message)` | write one line; return `false` if the level is too low |
| `format(level, message) -> Option<String>` | the line, without writing it |
| `level`, `set_level`, `target`, `set_target` | read or change the settings |
| `timestamps`, `set_timestamps` | whether lines start with the time; on by default |
| `format_line(level, target, message, timestamp) -> String` | makes a line without a logger |

Times are in UTC. An empty target is left out of the line.
