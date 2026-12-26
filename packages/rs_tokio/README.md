# rs_tokio

The API of the Rust crate `tokio` 1 on threads, for programs made by
`shibac import`. A future is a call that waits, so what took a future takes a
closure.

```shiba
use rs_tokio::Select2
use rs_tokio::select2
use rs_tokio::spawn
use rs_tokio::sync::mpsc
use rs_tokio::time
use std::time::Duration

fn main() {
    let (tx, rx) = mpsc::channel(8)
    let mut rx = rx
    let task = spawn(move fn() { tx.send("hello") })
    let first = select2(
        fn() { rx.recv() },
        fn() { Some(time::sleep(Duration::from_secs(1))) },
    )
    match first {
        Select2::A(text) => println("{text}")
        Select2::B(()) => println("nothing came")
    }
    let _ = task.wait_task()
}
```

The program needs `panic = "unwind"` in its profile, which `shibac import` writes.

| in Rust | here |
|---|---|
| `tokio::spawn(work())` | `spawn(fn() { work() })` |
| `handle.await` | `handle.wait_task()`, also for a `oneshot::Receiver` and a `Box<dyn FnOnce() -> T>` (`use rs_tokio::WaitTask`) |
| `Box::pin(work())` | `Box::new(once(fn() { work() }))`; to go on with it by `&mut`, make it a task of a `task_scope` |
| `timeout(limit, work()).await` | `time::timeout(limit, fn() { work() })` |
| `timeout(limit, m.lock().await.work()).await` | `time::timeout(limit, on(&mut m.lock(), move fn(g) { g.work() }))`: the lock is held to the end of the statement |
| `join!(a(), b())` | `join2(fn() { a() }, fn() { b() })`, up to `join6` |
| `select! { x = a() => .., Some(y) = b() => .. }` | a `match` on `select2(fn() { Some(a()) }, fn() { b() })`, up to `select6`; a branch that gives `None` is out |
| `select! { biased; .. }` | `biased(fn() { select2(..) })` |
| `#[tokio::test(start_paused = true)]` | `#[test]`, with the body in `time::paused(fn() { .. })` |
| `task_local! { static ID: u32; }` | `static ID: LocalKey<u32> = LocalKey::new()`, and `ID.scope(1, fn() { work() })` |
| `cell.get_or_init(\|\| work()).await` | `cell.get_or_init(fn() { work() })` |
| `let mut f = pin!(work())`, then `&mut f` | `let mut f = s.task(fn() { work() })` in a `task_scope(fn(s) { .. })`, then `f.wait_task()` |

- `task`: `spawn`, `spawn_blocking`, `yield_now`, `block_in_place`, `JoinHandle`,
  `AbortHandle`, `JoinError`, `LocalKey`, `JoinSet` (without task ids,
  local tasks, `spawn_on`, `spawn_blocking_on`, `poll_join_next` and `build_task`).
- `time`: `sleep`, `sleep_until`, `timeout`, `timeout_at`, `interval`, `interval_at`,
  `Instant`, `pause`, `resume`, `advance`.
- `sync`: `Mutex`, `RwLock`, `OnceCell`, `Barrier`, `Notify`, `Semaphore`, `mpsc`,
  `oneshot`, `watch`, `broadcast` (without weak senders),
  and `ProcessLock`, which tokio does not have: tests, each a process, take turns with it.
- `net`: `TcpListener`, `TcpStream` and its owned halves, `lookup_host`.
- `io`: `AsyncReadExt`, `AsyncWriteExt`, `AsyncSeekExt`, `AsyncBufReadExt`, `BufReader`,
  `BufWriter`, `BufStream`, `Lines`, `Split`, `copy`, `copy_buf`, `split`, `duplex`, `empty`,
  `sink`, `repeat`, `stdin`, `stdout`, `stderr`.
- `fs`: all functions of the module, `File`, `OpenOptions`, `DirBuilder`, `ReadDir`.
- `process`: `Command`, `Child` and its pipes. `signal`: `ctrl_c` and `unix::signal`.
- `runtime`: `Runtime`, `Builder`, `Handle`.
- `raw`: what a package needs to make waits of its own; tokio has none of it.

## Stopping

An `abort`, a `timeout` that passes and a `select` another branch won end the work at
its next wait in this package, and drop what it holds, as dropping a future does.
They use `std::panic::cancel`: no panic is reported and no lock is poisoned. Branches
of one `select` or `join` run one at a time, when the thread that waits for them polls
them, so a branch that has not returned from a wait has taken nothing, also when it is
itself a `select` or `join`.

## Differences from Rust

- Tasks and branches are threads, so what they share has to be `Send`, also in a
  branch.
- Starting a thread for each branch costs more than polling a future.
- Code that blocks outside this package (`std::thread::sleep`, `std::fs`) is not
  stopped until it waits here. Nor is a host name's lookup in `TcpStream::connect`.
- A call of `fs` or `File` is a plain call of `std::fs`: a stop is seen before and after it,
  and a `select` that another branch won waits for it to return.
- A write to a `File` is done when it returns: `flush` has nothing left to do.
- `io::split` needs a stream that is `io::Shared`: `TcpStream` and `DuplexStream` are.
- All of a program's `Stdin`s share one thread that reads ahead; do not mix them with
  `std::io::stdin`.
- `Command::output` and `status` that are kept as closures start the child when they are called.
- `signal` knows the signals of `std::signal`; do not use both in one program.
- On Windows a thread reads and writes a child's pipes, so a write that began is not
  stopped, and a child's end is seen up to 5 ms late.
- A task of a `task_scope` has the task locals of the task that first waited for it.
- `io::copy` flushes the writer after each part it copied.
- `fs::OpenOptions` is not `Clone`.
- `std::panic::catch` around a wait catches the stop, and the next wait stops again.
  `catch_unwind` lets the stop through.
- A `Drop` that panics while work is stopped ends the program.
- A `Drop` that waits, which Rust has no way to write, may be cut short if its task is
  stopped. The drop of a result nobody takes is not.
- `Notify::notified()` waits at once. Code that makes the future first, then checks a
  condition, then awaits is `let heard = notify.listen()`, the check, `heard.wait_task()`.
- `{:?}` of a channel's ends shows only which type they are.
- A `watch::Ref` is not `Send`, so a branch cannot return one: return what is needed of
  the value, as in `rx.wait_for(..).map(fn(r) { r.clone() })`.
- A kept task may only borrow what outlives its `task_scope`.
- `time::pause` holds for the task that calls it, what it runs and what it spawns from
  then on, not for tasks that run already. The clock goes on when all of these wait in
  this package, so a `std::sync::mpsc` or a `join` of a thread keeps it still. Of two
  tasks that wake at the same time, either may run first. After a `block_on` the clock
  stays with its `Runtime`, and stands still until the next one.
- A `time::Instant` is not a `std::time::Instant`: use `from_std` and `into_std`.
- A `Runtime`'s settings have no effect, dropping one does not stop its tasks, and
  any thread may wait; `Handle::try_current` still says which threads are tasks.

Left out: UDP and Unix sockets, `task::LocalSet`, `io::copy_bidirectional`, `io::simplex`,
`File::try_clone`, a guard's `map`, a `Command`'s `pre_exec`, `uid`
and `gid`, and the signals of Windows other than `ctrl_c`. A use of one does not compile.
