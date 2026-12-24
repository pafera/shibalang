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

It has `kill`, `killpg`, `getpid`, `getppid`, `getpgid`, `getsid`, `setsid`,
`setpgid`, `getuid`, `geteuid`, `getgid`, `getegid`, `clock_gettime`, the signals
`SIGHUP`, `SIGINT`, `SIGQUIT`, `SIGKILL` and `SIGTERM`, the clocks, `EPERM` and
`ESRCH`.

A type starts with a capital: `pid_t` is `PidT`, `uid_t` is `UidT`, `gid_t` is
`GidT`, `clockid_t` is `ClockidT`, `time_t` is `TimeT` and `timespec` is `Timespec`.
