## 9. Concurrency

There is no `async`/`await`. Programs use threads, channels, `Notify` and `net::Server` (blocking workers over one `net::Poller`, §10).

**Threads**

- `thread::spawn(move fn() { ... }) -> JoinHandle<T>` starts an OS thread. `Send` and `Sync` are auto traits, checked at `spawn`.
- `thread::scope(fn(s: &Scope) { ... })` joins every thread that `s.spawn(...)` started before it returns. So a spawned closure may borrow what the `scope` call outlives, but nothing local to the closure that `scope` was given. A helper that spawns on borrowed data names how long it lives: `fn measure<'env>(s: &Scope<'env>, text: &'env str)`. If a thread panicked and was not joined, `scope` panics with that thread's code once the joins are done. `scope` returns nothing: the closure writes its result into a captured local.
- An owned `dyn` is `'static` (`Static`), as in Rust. `Box<dyn Fn() -> i32 + Send>` (or in `Arc`/`Rc`) may cross to another thread, and a boxed closure that borrows cannot be passed where one is expected (`E0748`). A closure `dyn` that names a lifetime (`Box<dyn Fn() -> i32 + '_>`, `+ 'a`) may borrow, and so may `&'a dyn Fn()`. Writing `+ Static` or `+ 'static` is the default.
- A stack overflow behaves as in Rust. It prints `thread 'main' has overflowed its stack` (`'<unnamed>'` for a spawned thread) and `fatal runtime error: stack overflow` on stderr, and aborts (`SIGABRT`). A fault outside the stack's guard page gets the default action. A handler installed before `main` (a sanitizer's) is kept, and a library loaded into another program installs none. This paragraph describes Linux and macOS.
- On `wasm32-wasip1` there are no threads. `thread::spawn` and `Scope::spawn` panic with `P0007`, and `available_parallelism` is 1. Locks, condvars, `Once` and atomics work on the one thread. A timed condvar wait sleeps until its timeout and times out.

**Locks and atomics**

- `Mutex<T>`, `RwLock<T>`, `Condvar`, `Once`, `Atomic*`, `OnceLock<T>` (`get`, `set`, `get_or_init`) and `LazyLock<T>` (made by its `fn() -> T` on first use; `Deref`, `force`). Their `new` is `const fn`, so `static RE: LazyLock<Regex> = LazyLock::new(make_re)` holds a run-time value.
- `AtomicI32`/`U32`/`I64`/`U64`/`Usize` also have `fetch_min` and `fetch_max`, which return the old value.
- `Mutex::with`/`with_mut` and `RwLock::with`/`with_mut` run a closure with the lock held, release it when the closure returns, and return the closure's result. The guard cannot outlive the call.
- `W0008` `mutex_atomic`: a `static X: Mutex<P>` whose every use in the package is a read `*X.lock()` or a write `*X.lock() = e`, where `P` is a `bool`, `i32`, `u32`, `i64`, `u64` or `usize` and the initializer is a literal or `const`. The fix is `AtomicP` with `load`/`store`. With a `*X.lock() += e` (`fetch_add` wraps), or a `let g = X.lock()` used only as `*g` (`swap`), it is a hint without a fix.
- `W0008` `lazy_flag`: a `bool` field of the struct in a `static S: Mutex<T>` that is only set to `true`, and is read as `if x.f { return }` at the start of a fn. It is a hint: use `LazyLock<Mutex<T>>`.

**`Arc` and `Rc`**

- They have Rust's methods: `strong_count`, `weak_count`, `downgrade`, `get_mut`, `make_mut`, `try_unwrap`, `into_inner`, `ptr_eq`. `Weak<T>` (`std::sync::Weak`, `std::rc::Weak`) has `upgrade`, `Weak::new`, `strong_count`, `weak_count`, `ptr_eq`.
- `get_mut` is `None` while another `Arc` or any `Weak` shares the value. `make_mut` clones into a new allocation when another `Arc` shares the value. When only `Weak`s do, it moves the value into a new one, and they then upgrade to `None`.
- The value drops when the strong count reaches zero, and the allocation is freed when the weak count does; the `Arc`s together hold one weak count. The allocation is a 16-byte header (the strong and weak counts) and then the value, which the `Arc` points at.
- `sync::Weak` is `Send`/`Sync` when `T: Send + Sync`; `rc::Weak` is neither.
- `Arc<T>` and `Rc<T>` coerce to `Arc<dyn Trait>`/`Rc<dyn Trait>` (with `+ Send + Sync`) where `Box<T>` coerces to `Box<dyn Trait>`, and are `'static` as it is. `Weak<T>` does not coerce; `Rc::downgrade` of an `Rc<dyn Trait>` gives a `Weak<dyn Trait>`.

**Channels**

- `channel::<T>() -> (Sender<T>, Receiver<T>)`, bounded and unbounded.
- `sync::watch::channel(init)` holds the latest value. `send` replaces it, `borrow()` copies it, `borrow_and_update()` marks it seen, and `changed()`/`changed_timeout(d)` wait for an unseen one (`Err` once every sender is gone).
- `sync::broadcast::channel::<T: Clone>(cap)` keeps the last `cap` values for every receiver. `Sender::send` never waits (`Err` gives the value back when no receiver is left), and `subscribe` adds a receiver. `Receiver::recv`/`try_recv`/`recv_timeout` return `RecvError::Lagged(n)` once to a receiver that fell `n` values behind, and `Closed` when every sender is gone.
- `Notify::notify_one` wakes one thread in `notified()`/`notified_timeout(d)`, or stores one permit for the next. `notify_waiters` wakes all that wait now and stores none.

**`Select`** waits on several sources at once.

- `sel.recv(&rx) -> usize` adds a source and returns its index: an `mpsc::Receiver<T>` (any `T: Send`), a `broadcast::Receiver<T>`, a `watch::Receiver` or a `CancelToken` (anything `Selectable`). `fs::Watcher` and `Signals` are not sources.
- `wait() -> usize` blocks until one is ready, and panics with no source. `wait_timeout(d) -> Option<usize>` gives up with `None`, and `try_wait()` does not block. `remove(i)` drops a source and keeps the other indices.
- A receiver is ready when a value is queued or every sender is gone (the next `try_recv` gives `Disconnected`, or broadcast's `Closed`). A broadcast receiver is also ready when it lagged, a watch receiver on an unseen value, and a token once cancelled. It stays ready until that receiver reads, so `wait` then `try_recv` never blocks.
- Each scan starts after the index returned last, so a source that is always ready does not starve the others.
- The `Select` shares each source's channel and does not borrow it, so the receiver stays usable, `&mut` included. It waits without polling and without a helper thread.

**`CancelToken`** is a cancellation flag that its clones share.

- `cancel()` (later calls do nothing), `is_cancelled()`, and `cancel_after(d)`.
- `child()` is cancelled with its parent, at once if the parent already is, and can be cancelled alone.
- `on_cancel(f) -> Registration`, with `f: FnOnce() + Send`, runs `f` exactly once: on the cancelling thread with no lock held, or at once on this thread if already cancelled. Dropping the `Registration` unregisters a callback that has not started, and `detach()` keeps it. A callback may register or drop registrations without deadlock.
- `wait()` blocks until the token is cancelled. `wait_timeout(d) -> bool` and `sleep(d) -> bool` return whether it is, as soon as it is.
- One timer thread serves every `cancel_after` deadline. The first call starts it, so a program that never calls it has no such thread. A pending deadline does not keep its token alive. On `wasm32-wasip1` `cancel_after` panics with `P0007`.

**`Semaphore::new(n)`** hands out `n` permits in order of arrival.

- `acquire() -> Permit` waits behind earlier callers. `try_acquire() -> Option<Permit>` succeeds only when a permit is free and nobody waits. `acquire_timeout(d) -> Option<Permit>` gives up. A `Permit` releases on drop.
- `set_permits(n)` may go below the permits in use: they stay valid, and new callers wait until enough are released. `available_permits()` counts the free ones.
- Clones share the permits. A `Permit` owns a share, so it may move to another thread.

**Signals**

- `SIGPIPE` is ignored, as in Rust, so a write to a closed pipe fails with `BrokenPipe`. A spawned child gets the default action back.
- `signal::catch(&[Signal])` catches `Interrupt`, `Terminate`, `Hangup`, `User1`, `User2` and `Child`. The `Signals` it returns is `Send` and `Sync`, and gives them out one at a time with `wait`, `wait_timeout` and `try_next`. `signal::reset` restores a default action.

**Time**

- `Duration::as_millis/as_micros/as_nanos` return `u128`, as in Rust; `as_*_u64` saturate.
- `Command::output_timeout(d)` kills a child (with its group) that outlives `d`, reaps it and returns `None`.
- `time::testing::pause()` makes the monotonic clock virtual until its guard drops; the clock then runs on from there at the real rate. A second `pause` panics. `thread::sleep` and every timeout based on `Condvar::wait_timeout` (channels, `Select`, `Semaphore`, `Notify`, `CancelToken` and its timer thread) wait on the virtual clock. `Instant::now` moves in two ways only:
  - `advance(d)` goes through each deadline on the way, and returns once the threads it woke block again or end. It panics when the clock is not paused.
  - Auto-advance counts every live thread. When each is in a timed wait, an untimed condvar wait or `join`, time jumps to the earliest deadline. When none runs, but one is blocked in I/O (reads, sockets, children, `flock`; not writes) or on a contended lock or `Once`, or was alive at `pause` and has not blocked since, that deadline waits out its span in real time. While any thread runs, time stands still.
- `SystemTime` and OS timeouts (socket, child, `Poller`) stay real. The virtual clock belongs to the process, and `shibac test` runs each test in its own process.
- `W0008` `sleep_poll`: a `thread::sleep` statement in a `loop`/`while` that leaves on a call's result. It is a hint with no fix: wait on what the call polls (`Child::wait_timeout`, `Signals::wait_timeout`, `Notify::notified_timeout`, `Condvar::wait_timeout`).

## 10. Standard Library

`std` ships with the compiler and has its version. `BufReader`, `fs` and `std::net` behave as in Rust where this section says nothing else.

```
std::io        Read, Write, Seek, Cursor, Error, ErrorKind, SeekFrom, copy, sink, empty, BufReader, BufWriter, stdin, stdout, stderr, stdout_fd, stderr_fd
std::fs        File, OpenOptions, read, write, append, Metadata, read_dir, create_dir_all
std::path      Path, PathBuf
std::env       args, var, vars, set_var, remove_var, scoped_var, scoped_unset, current_dir, consts::{OS, ARCH, FAMILY}
std::process   Command, Child, Stdio, ExitStatus, Output, exit, abort, id, kill, kill_group, Command::spawn_pty, PtyChild, Pty
std::net       TcpListener, TcpStream, UdpSocket, SocketAddr, IpAddr, lookup_host, ToSocketAddrs, Poller, Waker, Server, Service, Step, detach, AddrParseError
std::time      Instant, Duration, SystemTime, DateTime, local_offset_at, days_from_civil, civil_from_days, testing::{pause, advance}
std::thread    spawn, scope, sleep, current, available_parallelism, Pool
std::sync      Mutex, RwLock, Arc, Weak, Condvar, Notify, Once, OnceLock, LazyLock, channel, broadcast, watch, atomic, Select, CancelToken, Semaphore
std::collections  BTreeMap, BTreeSet, VecDeque, BinaryHeap
std::fmt       Display, Debug, format, write
std::str       parsing, splitting, utf8
std::mem       size_of, align_of, swap, replace, take, forget, drop, ManuallyDrop
std::num       NonZeroU32, NonZeroU64, NonZeroUsize, Wrapping, TryFromIntError, ParseIntError, ParseFloatError, ParseBoolError, ParseCharError, ParseError, IntErrorKind
std::iter      once, empty, repeat, repeat_n, from_fn, successors, zip, Iterator, IntoIterator, DoubleEndedIterator, ExactSizeIterator
std::array     from_fn, TryFromSliceError; `[T; N]` of every length: map, the derivable traits, IntoIterator, AsRef<[T]>, TryFrom<&[T]>
std::ptr       null; unsafe: read, write, copy
std::error     Error trait
std::json      Value, Object, Number, Writer, parse, to_string, pretty, pretty_with, from_str, from_value, derive(Serialize, Deserialize)
std::signal    catch, reset, Signals, Signal
std::random    fill, u64, u32, range, uuid_v4 (OS CSPRNG)
std::encoding  hex, base64, base32, percent, Engine, DecodeError
std::hash      Hash, Hasher, DefaultHasher, fnv1a
std::normalize nfc, nfd, is_nfc, fold_name (NFC then lowercase), UnicodeNormalization (`s.nfc()`, `s.nfd()`; UAX #15 NFC/NFD, tables from the UCD; NFKC/NFKD are not provided)
std::include   include_bytes, include_str
std::test      assert, assert_eq, assert_ne, assert_err, bench
std::ffi       CStr, CString, CInt, CChar, OsStr
std::os        unix (also on Windows), fd; windows: ffi (encode_wide, from_wide), io (handles), process (creation_flags)
std::python    Interpreter, PyObject, Gil (feature "python")
```

**Names from Rust.** `std::collections::HashMap`/`HashSet` are `Map`/`Set`, and `std::sync::mpsc` is the channel of `std::sync`. `std::io::BufRead` has `fill_buf`, `consume`, `read_until` and `read_line`; `lines` is inherent. `std::f64::consts` and `std::f32::consts` hold `PI` and the rest. Integers and floats have the lossless `T::from(x)`/`x.into()` and `from_str_radix`. Integers, `u8` and `bool` have the `rem_euclid`, `abs_diff`, `is_ascii_*` and `then_some` families.

- An unsuffixed literal takes the integer type its use asks for, later uses included. A method every integer type has (`n.to_string()`, `n.max(1)`) leaves it open.
- `for x in it` takes any `I: IntoIterator`: also a `&` or `&mut` to a `Map`, `BTreeMap` or `VecDeque`, and a `&` to a `Set` or `BTreeSet`. `zip` and `chain` take anything `IntoIterator`. Iterators, slices, `Vec`, `String` and `str` have Rust's method names (`flat_map`, `flatten`, `peekable`, `partition`, `scan`, `cycle`, `drain(range)`, `concat`, `split_at`, `chunks_mut`, …). `try_for_each` and `try_fold` stop on an `Option`, a `Result` or a `ControlFlow`.
- A `BTreeMap` looks a key up by anything the key compares with (`tree.get("k")`), in `split_off` too.

**Hashing.** `hash::Hasher`, `hash::Hash` (`fn hash<H: Hasher>(&self, state: &mut H)`) and `hash::DefaultHasher` (SipHash-1-3 with keys 0 and 0) are Rust's, and `finish()` gives Rust's values. Each typed write is little-endian, and a string ends with `0xff`. `Map` and `Set` hash with `hash::KeyedHasher` instead: wyhash with a seed per process, which is faster than SipHash.

**Environment and processes.**

- `env::var` returns `Result<String, VarError>` (`E0333`'s fix turns an `Option` pattern on a `Result` into `Ok`/`Err(_)`).
- `env::consts::OS` (`"macos"`, `"linux"`, `"windows"`, `"wasi"`), `ARCH` and `FAMILY` (`"unix"`, `"windows"`, `"wasm"`) give `#[cfg(target_os = ..)]`'s answers as values.
- shiba adds `env::hostname`, `env::user_id_of_name`/`group_id_of_name` and `fs::set_umask` (returns the old mask), and has Rust's `env::current_exe` and `File::lock`/`try_lock`/`lock_shared`/`unlock` (`flock`; `try_lock` on a held lock is `WouldBlock`). On `wasm32-wasip1` these panic with `P0007`. `io::stdin_is_terminal`/`stdout_is_terminal`/`stderr_is_terminal` work everywhere.
- `process::kill(pid, sig)`/`kill_group` signal any process (id 0 is `InvalidInput`). `ExitStatus` prints as Rust's: `exit status: 1`, `signal: 11 (SIGSEGV)`, and `signal: 11 (SIGSEGV) (core dumped)` when `core_dumped()`, with this platform's signal numbers and names.
- `Command::get_program`/`get_args`/`get_envs`/`get_current_dir` report what the builder was given. The two iterators yield `OsStr` by value; `get_envs`' value is `None` for a variable it removes.
- `Sender::try_send` never waits (`TrySendError::Full`/`Disconnected` give the value back).

**Files.** `Path::join` returns a `PathBuf`. `Metadata::changed()`/`ctime()` is the inode change time. A path that is not UTF-8 keeps its bytes (`PathBuf::from_os`; `as_str` is lossy, `path_bytes` exact). shiba adds:

- `fs::remove` (a file or an empty directory), `rename_noreplace`, `create_dir_with_mode` and `available_space`.
- `clone_tree(from, to)`: `Ok(true)` when cloned with shared storage (macOS `clonefile`), `Ok(false)` when the system cannot clone and nothing was made.
- `write_atomic(path, contents)`/`write_atomic_mode(.., mode)`: writes `<path>.tmp.<pid>.<n>`, syncs it, renames it over `path` and syncs the directory. A name near 255 bytes uses `.tmp.<pid>.<n>`. The temporary file is removed on failure. `AtomicOptions::new()` `.mode(m)`/`.fsync(false)` `.write(path, contents)` sets an exact mode, or skips the syncs (atomic, not durable).
- `fs::TempDir` (`new`, `with_prefix`, `new_in`, `path`, `keep`; mode 0700, removed with its contents on drop) and `fs::NamedTempFile` (`new`, `new_in`, `path`, `file`, `persist(to)`; mode 0600, removed on drop). Both have random names under `env::temp_dir()`.
- `fs::Dir::open(path)` keeps a directory open, so a child is opened by name without resolving the path again. A name with `/` is `InvalidInput`, and a missing one `NotFound`. `Unsupported` on `wasm32-wasip1` and Windows.
  - `open_dir_at(name)` and `open_file_at(name)` (read-only) refuse a symbolic link with `ELOOP`.
  - `open_file_at_with(name, options)` takes any `OpenOptions`; `nonblocking` and `regular_file_only` open a FIFO without waiting.
  - `create_file_at(name, mode, create_new)` does not follow a link, and fails on an existing file when `create_new`.
  - `rename_at(from, to_dir, to)`, `metadata()`, and `sync_all()`, after which a create or rename in the directory survives a crash.
- `fs::remove_dir_all` never follows a link, at any depth, even one swapped in while it runs.
- `fs::Watcher::new(path, recursive)` watches a file or a directory's entries (`recursive`: its subdirectories' too, new ones included). `recv`, `recv_timeout` (`Ok(None)` on timeout) and `try_recv` return `fs::Event { path, kind }`. `Unsupported` on `wasm32-wasip1` and Windows.
  - `EventKind` is `Create` (made or moved in), `Modify`, `Remove`, `Rename` (moved away: the old path) or `Other` (events were lost: the root). More than 4096 queued events become one `Other` on the root.
  - Events that are ready together merge per path: create then modify is `Create`.
  - macOS uses one descriptor per entry, and raises the soft `RLIMIT_NOFILE` to the hard one.
- `std::walk` is `ignore`'s `WalkBuilder`/`Walk` plus walkdir's `skip_current_dir` and `filter_entry`. A serial walk also has `max_entries`, `max_time` and `cancel`, and `Walk::report()` says which stopped it.

**Errors.** `std::ops::Coded<E> { code: &'static str, error: E }` (not in the prelude) is what `Result<T, E>::or_code(code)` puts in the `Err`. `?` then ends through `FromResidual<Coded<E>>`, or returns it as it is in a fn that returns `Result<T, Coded<E>>`. `Option` has no such form (`ok_or(..)?`). `FromStr::Err` is the impl's `type Err` (`ParseError` when it names none). std's are Rust's (`ParseIntError`, `ParseFloatError`, `ParseBoolError`, `ParseCharError`; `Infallible` for `String`), each `Into<ParseError>`.

**Time.** `time::UNIX_EPOCH` and `SystemTime::UNIX_EPOCH` are the epoch, and `SystemTime::unix_seconds()` is the whole seconds since it (saturating). `DateTime` converts to and from `SystemTime` in UTC or local time, formats with the `strftime` subset `%Y %m %d %H %M %S %3f %6f %9f %j %a %A %b %B %y %e %z %:z %Z %s %%`, and prints RFC 3339 and HTTP dates. `DateTime::parse` reads both (IMF-fixdate, RFC 850, asctime; fractional seconds, a leap second as `:59`) and `YYYY-MM-DD[ HH:MM[:SS]]` in local time.

**Networking.** `net::lookup_host` resolves a name. `TcpStream::send_file(&File, offset, len)` uses `sendfile`, or else a copy loop.

- `net::Server::new(listener, service)` serves TCP on a fixed pool of blocking workers over one `net::Poller` (`add_once`, `rearm` and `wait_one` hand a ready descriptor to one waiting thread). Set `workers(n)` (default: one per CPU), `max_connections(n)` and `idle_timeout(Option<Duration>)`, then call `start()` for a `ServerHandle` (`shutdown`, `join`) or `run()`.
- A `Service` has a `Conn` type and `on_open(&self, TcpStream, SocketAddr) -> Option<Conn>`. `on_readable(&self, &mut Conn) -> Step` returns `Step::Keep` to park the connection until it is readable again, or `Step::Close` to drop it. `has_input(&self, &Conn) -> bool` says whether input is already buffered.
- A handler that will wait for long calls `net::detach()` first: a replacement worker starts, and the calling thread ends with the call.
- `thread::Pool::new(n)` runs `execute(f)` jobs on `n` threads. A job that panics ends only itself, and `join()` returns the first job panic.

**Formatting.** `format("x={x} y={:?}", p.y)`. A hole takes Rust's whole spec, `{[arg][:[[fill]align][+][#][0][width][.precision][type]]}` (`{:.3}`, `{:>8}`, `{:08b}`, `{:#x}`, `{:#?}`, `1$`, `name$`, `.*`, types `? x X b o e E`; `arg` is an index or a name in scope), and prints what Rust prints. A base on a value that is not an integer is `E0732`; any other mistake is `E0730`.

The packages in `packages/` are not part of `std`. Each is an ordinary package with its own version (§12.3).
