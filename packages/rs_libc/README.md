# rs_libc

A few calls of the Rust crate `libc`, for programs made by `shibac import`, on
Linux and macOS. In a new program, use `std::process` and `std::time`.

```shiba
fn main() {
    let running = unsafe {
        rs_libc::kill(1234, 0)
    } == 0
    println("{running}")
}
```

It has the calls `kill`, `killpg`, `getpid`, `getppid`, `getpgid`, `getsid`, `setsid`,
`setpgid`, `getuid`, `geteuid`, `getgid`, `getegid`, `waitpid`, `tcgetpgrp`,
`tcsetpgrp`, `clock_gettime`, `getloadavg`, `umask`, `getrlimit`, `setrlimit`,
`close`, `dup`, `dup2`, `pipe`, `isatty`, `flock`, `read`, `write`, `fsync`, `open`,
`openat`, `stat`, `lstat`, `fstat` and, on macOS, `clonefile`; and the usual signals,
clocks, errors, limits and flags of `open` and `flock`.

`open` and `openat` take no mode, so they cannot create a file: use `std::fs`. A
`c_char` is a `u8`, as `CString::as_ptr` gives it in shiba.

A type starts with a capital: `pid_t` is `PidT`, `uid_t` is `UidT`, `gid_t` is
`GidT`, `clockid_t` is `ClockidT`, `time_t` is `TimeT`, `c_int` is `CInt`, `rlimit` is
`Rlimit`, `timespec` is `Timespec` and the struct `stat` is `Stat`.
