# rs_portable_pty

Programs in a pseudo-terminal, with the API of the Rust crate `portable-pty` 0.8, over
`std::process::Pty`, for programs made by `shibac import`.

```shiba
use rs_portable_pty::CommandBuilder
use rs_portable_pty::PtySize
use rs_portable_pty::native_pty_system
use std::io::Read

fn main() {
    let pair = native_pty_system().openpty(PtySize::default()).unwrap()
    let mut child = pair.slave.spawn_command(CommandBuilder::new("tty")).unwrap()
    drop(pair.slave)
    let mut text = String::new()
    pair.master.try_clone_reader().unwrap().read_to_string(&mut text).unwrap()
    println("{text}{}", child.wait().unwrap())
}
```

Differences from Rust:

- The terminal opens when its program starts. A reader or writer taken before that
  waits for the start, and `as_raw_fd` is `None` until then.
- A terminal takes one program; a second `spawn_command` is an error.
- `PtySize`'s pixels are kept but not passed on.
- A variable of the environment that the program sets must be UTF-8. One it inherits
  may be anything.
- `ExitStatus::signal` is there, as in 0.9.

On macOS, as with the crate, a program does not end before its output is read: read in
another thread while you `wait`.

Left out: serial ports, `tty_name`, `get_termios`, `controlling_tty` and the Windows types.
