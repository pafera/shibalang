# Notes for coding agents

Read [CONTRIBUTING.md](CONTRIBUTING.md) first. It covers setup, tests and the rules for a change. These are the points agents most often miss:

- After a change under `crates/`, rebuild with `cargo build --release -p shibac` before you use `target/release/shibac`. A parse error inside `std/src` means the binary is old.
- Run `sh scripts/ci.sh affected` while you work, not the whole suite.
- To see how shiba differs from Rust, run `target/release/shibac primer`.
- Do not loosen a test, or bless a fixture, to make a failure go away.
- Limit memory and time when you run a program meant to break the compiler.
- A plain `shibac check` starts a background process. Set `SHIBA_DAEMON=0` in scripts and measurements.
