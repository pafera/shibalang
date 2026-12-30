//! `shibac primer`: the compact context a model needs before writing shiba.
//!
//! Part 1 (the rules that differ from Rust), part 2 (the accepted Rust
//! spellings) and part 4 (the workflow loop) are [`PROSE`]; part 3, the std
//! surface, is built from the std sources by [`std_surface`].

use std::fs;
use std::path::Path;

use shiba_diag::ErrorSink;
use shiba_fmt::signatures;
use shiba_lexer::tokenize;
use shiba_parser::parse_file;
use shiba_span::SourceMap;

/// Parts 1, 2 and 4 of the primer; [`text`] appends the std surface.
pub const PROSE: &str = include_str!("primer.md");

/// The std modules (`std/src/<m>.shiba`) whose signatures the primer lists.
pub const LEAN_MODULES: [&str; 36] = [
    "prim",
    "char",
    "str",
    "string",
    "vec",
    "slice",
    "option",
    "result",
    "iter",
    "iter_ext",
    "collections",
    "fmt",
    "io",
    "env",
    "fs",
    "glob",
    "walk",
    "net",
    "time",
    "process",
    "cmp",
    "convert",
    "clone",
    "default",
    "hash",
    "ops",
    "boxed",
    "cell",
    "rc",
    "mem",
    "num",
    "panic",
    "error",
    "json",
    "thread",
    "sync",
];
/// `std` modules the primer leaves out, each with the reason. A module here is
/// one a model is never shown; `shibac api` still lists it, and
/// [`the_lean_surface_names_only_what_std_has`] fails on a module that is in
/// neither this list nor [`LEAN_MODULES`].
#[cfg(test)]
pub const LEAN_DROP: [(&str, &str); 48] = [
    ("ascii", "exactly Rust's `std::ascii`"),
    ("any", "`Any` and `TypeId`, exactly Rust's"),
    ("any_tests", "tests"),
    (
        "process_lock",
        "SPEC §13 names it; tests that share a port use it",
    ),
    (
        "encoding",
        "the primer names it; `shibac api --search` finds the rest",
    ),
    (
        "borrow",
        "`Borrow` is `#[not_prelude]`; map lookups take `K: PartialEq<Q>`",
    ),
    (
        "os",
        "Rust's `std::os::unix::fs` spellings; the methods are inherent",
    ),
    ("alloc", "allocator plumbing; no program calls it directly"),
    ("array", "array impls; `vec![..]` and `for` show their use"),
    ("backtrace", "Rust's interface; every one says unsupported"),
    ("hint", "`black_box` and `spin_loop`, exactly Rust's"),
    (
        "bench_tests",
        "the map benchmarks; `shibac bench` runs them",
    ),
    ("f32", "Rust's `std::f32::consts`, as in Rust"),
    ("f64", "Rust's `std::f64::consts`, as in Rust"),
    ("i8", "Rust's deprecated `std::i8::MAX`, as in Rust"),
    ("i16", "Rust's deprecated `std::i16::MAX`, as in Rust"),
    ("i32", "Rust's deprecated `std::i32::MAX`, as in Rust"),
    ("i64", "Rust's deprecated `std::i64::MAX`, as in Rust"),
    ("i128", "Rust's deprecated `std::i128::MAX`, as in Rust"),
    ("isize", "Rust's deprecated `std::isize::MAX`, as in Rust"),
    ("u8", "Rust's deprecated `std::u8::MAX`, as in Rust"),
    ("u16", "Rust's deprecated `std::u16::MAX`, as in Rust"),
    ("u32", "Rust's deprecated `std::u32::MAX`, as in Rust"),
    ("u64", "Rust's deprecated `std::u64::MAX`, as in Rust"),
    ("u128", "Rust's deprecated `std::u128::MAX`, as in Rust"),
    ("usize", "Rust's deprecated `std::usize::MAX`, as in Rust"),
    ("ffi", "raw `extern \"c\"` types, behind `import c`"),
    ("impls", "impls for primitives the kept types already show"),
    (
        "include",
        "`include_str`/`include_bytes`, shown as `!` spellings in §2.1",
    ),
    ("int128", "`i128`/`u128` methods, exactly Rust's"),
    (
        "int_ext",
        "integer methods (`checked_pow`, `isqrt`, `ilog`, ..), exactly Rust's",
    ),
    ("intrinsics", "compiler intrinsics"),
    ("lib", "the crate root"),
    ("libc", "raw C bindings, behind `import c`"),
    ("marker", "marker traits, all in the prelude"),
    ("normalize", "NFC and NFD, niche; `shibac api` lists it"),
    ("ops_prim", "the primitives' operator impls"),
    (
        "path",
        "`Path`/`PathBuf` reach a program through `std::fs`, which is listed",
    ),
    ("prelude", "the prelude is already in scope"),
    ("ptr", "unsafe raw-pointer operations"),
    ("python", "the Python bridge, used by `shibac` itself"),
    ("random", "one call, `random::u64()`"),
    ("signal", "platform-level signal handling"),
    ("test", "the `#[test]` harness"),
    ("tests", "std's own tests"),
    ("tuple", "tuple impls"),
    ("tuple_big", "impls for tuples of 7 to 12"),
    ("unicode", "the case tables behind `char::to_lowercase`"),
];

/// `prim` types the primer omits: their methods mirror a kept type's.
pub const LEAN_PRIM_DROP: [&str; 10] = [
    "i8", "i16", "i32", "isize", "u8", "u16", "u32", "u64", "usize", "f32",
];
const LEAN_PRIM_NOTE: &str =
    "// Other integers have i64's methods (unsigned: no abs, signum); f32 f64's\n";
/// The surface header: the three tiers and the global rules tier 2 assumes.
const LEAN_NOTE: &str = "// Left out: items exactly Rust's, and rare ones; `shibac api std::<m>[::<Type>]` lists all\n// Rules: a path is `P: AsPath`; OS text is `&str`/`String` (`DirEntry::file_name` is Rust's `OsString`); I/O fails with `io::Error`, parsing with `ParseIntError` etc.; no `Ordering` arguments; `Map`/`Set` for `HashMap`/`HashSet`; a lock gives its guard, not a `Result`; `Metadata::modified` etc. return the value\n// `Type: a, b` are Rust's (or its usual crate's) under these rules; a signature is shiba's own or differs; `// std::m: A, B` is an index of a rarely used module\n";
/// Tier 3: [`LEAN_MODULES`] the surface shows as one index line, its types
/// and free functions. Chosen by `use std::<m>` and `<m>::` counts over
/// `eval/tasks/*/reference.shiba` (at most two tasks each).
pub const LEAN_INDEX: [&str; 10] = [
    "glob", "walk", "net", "time", "thread", "panic", "num", "mem", "hash", "boxed",
];
/// Items the primer omits because they are Rust's, name and meaning: see the
/// file's header. [`as_rust`] reads it.
pub const AS_RUST: &str = include_str!("primer_as_rust.txt");

/// Tier 2: items listed by name only; see the file's header.
pub const RUST_SHAPED: &str = include_str!("primer_rust_shaped.txt");

/// [`AS_RUST`] as `(module, prefix)` pairs.
pub fn as_rust() -> Vec<(&'static str, &'static str)> {
    sections(AS_RUST)
}

/// [`RUST_SHAPED`] as `(module, prefix)` pairs.
pub fn rust_shaped() -> Vec<(&'static str, &'static str)> {
    sections(RUST_SHAPED)
}

/// A `[module]`-sectioned prefix file as `(module, prefix)` pairs.
fn sections(text: &'static str) -> Vec<(&'static str, &'static str)> {
    let mut module = "";
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            Some(name) => module = name,
            None => out.push((module, line)),
        }
    }
    out
}

/// Whether `line`, a signature, is the item `prefix` names.
fn names_item(line: &str, prefix: &str) -> bool {
    let line = line.strip_prefix("pub ").unwrap_or(line);
    let line = line.strip_prefix("const ").unwrap_or(line);
    line.strip_prefix(prefix)
        .is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
}
/// Items the primer omits: a line starting with one of these (then no
/// identifier character) is dropped. Rare, platform-level or internal.
pub const LEAN_OMIT: &[&str] = &[
    // Exactly Rust's; no map takes one.
    "trait BuildHasher",
    "struct RandomState",
    // Called by the compiler only.
    "fn assigned_by_ref",
    // The bound of `Option::as_deref`.
    "trait DerefView",
    // As `Mutex::lock_result`, which stays: Rust's call with the poison error.
    "fn Mutex<T>::try_lock_result",
    "fn Mutex<T>::into_inner_result",
    "fn RwLock<T>::into_inner_result",
    "fn RwLock<T>::read_result",
    "fn RwLock<T>::write_result",
    "fn RwLock<T>::try_read_result",
    "fn RwLock<T>::try_write_result",
    "fn Condvar::wait_result",
    "fn Condvar::wait_while_result",
    "fn Condvar::wait_timeout_result",
    "fn Condvar::wait_timeout_while_result",
    // `into_iter` reads the same.
    "fn Deserializer<'a>::next_as",
    // Called by derived impls only.
    "fn unread",
    "fn read_flat",
    "fn keys_through",
    "fn read_tagged",
    "fn duplicate_field",
    "fn no_field",
    "fn no_default",
    "fn is_placed",
    "fn found",
    "fn tag_of",
    "fn tag_alone",
    "fn no_variant",
    "fn member_at",
    "fn read_at",
    "fn read_at_or_default",
    "fn require_at",
    "fn check_once",
    "fn read_adjacent",
    "fn unknown_field",
    "struct Reader<",
    "fn Reader<",
    "fn missing_content",
    "fn check_length",
    "fn is_fitted",
    "fn read_as_written",
    "fn read_other_variant",
    // For a package that reads settings; `shibac api std::json` lists them.
    "enum Wanted",
    "fn from_value_fitted",
    // Named by an attribute that the importer writes.
    "fn always",
    // `Deserializer::into_iter` steps by it.
    "fn Deserializer<'a>::next_value",
    // The types of a lock's `_result` calls.
    "type LockResult",
    // `str::get` takes a range itself.
    "fn str::get_range",
    "fn str::get_mut_range",
    // As `get_range`, mutably.
    "fn [T]::get_mut_range",
    "type TryLockResult",
    // serde_json's mutable accessors, by name; `shibac api std::json` lists them.
    "fn Value::as_array_mut",
    "fn Value::as_object_mut",
    "fn Value::get_mut",
    "fn Value::pointer_mut",
    // `std::os::unix::fs` trait methods, inherent here.
    "fn Permissions::set_mode",
    "fn Metadata::size",
    // Process and environment extras; `shibac api` lists them.
    "struct VarsOs",
    "fn vars_os",
    "enum Rlimit",
    "fn Command::setsid",
    // `CommandExt` on Windows, inherent here, and its getter.
    "fn Command::creation_flags",
    "fn Command::get_creation_flags",
    "fn Command::umask",
    "fn Command::rlimit",
    "fn Command::parent_death_signal",
    // The Landlock and soft-limit extras; `shibac api` lists them.
    "fn uid",
    "fn gid",
    "enum LandlockEnforcement",
    "fn landlock_abi",
    "struct LandlockRuleset",
    "fn LandlockRuleset::new",
    "fn LandlockRuleset::deny_net",
    "fn LandlockRuleset::allow_read",
    "fn LandlockRuleset::allow_write",
    "fn LandlockRuleset::status",
    "fn Command::rlimit_soft",
    "fn Command::landlock",
    // The core-dump bit Rust's `ExitStatusExt` has; `shibac api` lists it.
    "fn ExitStatus::core_dumped",
    // Rust's `Command` getters, which few programs call; `shibac api` lists them.
    "fn Command::get_program",
    "fn Command::get_args",
    "fn Command::get_envs",
    "fn Command::get_current_dir",
    // The pty extras, Unix-only and one tool's; `shibac api` lists them.
    // `fn Pty::write_all` stays: it is the only `write_all` in the surface, and
    // the reference solutions call it on `File` and `TcpStream`.
    "fn Command::spawn_pty",
    "struct Pty",
    "struct PtyChild",
    "fn Pty::fd",
    "fn Pty::read",
    "fn Pty::try_clone",
    // The pty foreground group and the two process probes, which only
    // a terminal host asks; `shibac api` lists them.
    "fn Pty::foreground_pgid",
    "fn name_of",
    "fn cwd_of",
    // Rust's `std::panic` catch and hook API; SPEC 03 names it.
    "trait UnwindSafe",
    "trait RefUnwindSafe",
    "struct AssertUnwindSafe",
    "trait UnwindCall",
    "fn catch_unwind",
    "fn catch",
    "fn resume_unwind",
    "struct PanicLocation",
    "struct PanicHookInfo",
    "type PanicInfo",
    "type Hook",
    "fn set_hook",
    "fn take_hook",
    // Rust's parse errors, by name; the `std::num` index lists them otherwise.
    "struct ParseIntError",
    "struct ParseFloatError",
    "struct ParseBoolError",
    "struct ParseCharError",
    // Rust's `std::num` wrappers, by name; the index lists them otherwise.
    "struct NonZeroU32",
    "struct NonZeroU64",
    "struct NonZeroUsize",
    "struct NonZeroI8",
    "struct NonZeroI16",
    "struct NonZeroI32",
    "struct NonZeroI64",
    "struct NonZeroIsize",
    "struct NonZeroI128",
    "struct NonZeroU8",
    "struct NonZeroU16",
    "struct NonZeroU128",
    "struct Saturating",
    "enum FpCategory",
    "type NonZero",
    "fn nonzero",
    "trait ZeroablePrimitive",
    "trait WrapInt",
    "trait SaturateInt",
    // Rust's, and rare; `shibac api` lists them.
    "struct SocketAddrV4",
    "struct SocketAddrV6",
    "struct TryFromFloatSecsError",
    "struct SystemTimeError",
    "struct BuildHasherDefault",
    "struct AccessError",
    "fn park",
    "fn park_timeout",
    "trait ValueLayout",
    "fn size_of_val",
    "fn align_of_val",
    "fn needs_drop",
    "struct Discriminant",
    "fn discriminant",
    "struct MaybeUninit",
    // What an import writes for Rust's own; a map ignores the hasher.
    "fn Map<K, V>::with_hasher",
    "fn Map<K, V>::with_capacity_and_hasher",
    "fn Set<T>::with_hasher",
    "fn Set<T>::with_capacity_and_hasher",
    "fn VacantEntry<'a, K, V>::insert_entry",
    "fn Error::from_cause",
    "fn ExitCode::exit_process",
    // The ranges `split_off` of a slice takes.
    "trait SplitOff",
    "trait SplitOffMut",
    "trait OneSidedRange",
    "struct Wrapping",
    // Rust's own names, no surprise to a Rust author.
    "fn i128::from_str_radix",
    "fn u128::from_str_radix",
    "fn i128::from",
    "fn u128::from",
    "fn str::rsplitn",
    "unsafe fn from_raw_parts",
    "unsafe fn from_raw_parts_mut",
    "fn Option<T>::get_or_insert",
    "fn Option<T>::insert",
    "fn Option<T>::take_if",
    "fn Error::context",
    "fn parse_unsigned128",
    "fn parse_signed128",
    "trait Saturate",
    "trait IntBounds",
    "trait IntToF64",
    "fn f64::from_int",
    "fn Option<Option<T>>::flatten",
    // `i64::saturating_from` is listed; these mirror it.
    "fn i128::saturating_from",
    "fn u128::saturating_from",
    // `str`-named twins of `[T]::slice`: there for a model that guesses them.
    "fn [T]::slice_from",
    "fn [T]::slice_range",
    "static mut WIDE_AT",
    "struct SpaceInfo",
    "struct MapIntoIter",
    "struct SetIntoIter",
    "struct VecDequeIntoIter",
    "struct BTreeMapIntoIter",
    "struct ObjectIntoIter",
    // serde_json extras.
    "fn Number::from_f32",
    "fn Value::sort_keys",
    "fn Object::sort_keys",
    "fn parse_slice",
    "fn from_slice",
    "fn Writer::raw",
    "fn Writer::into_bytes",
    "struct AppDirs",
    "fn app_dirs",
    "struct Union",
    "struct Intersection",
    "struct Difference",
    "struct SymmetricDifference",
    "struct IterDeque",
    "struct IterMutDeque",
    "struct ValuesMut",
    "struct BTreeValuesMut",
    "struct BTreeIterMut",
    "struct BTreeUnion",
    "struct BTreeIntersection",
    "struct BTreeDifference",
    "struct BTreeSymmetricDifference",
    "struct ObjectKeys",
    "struct ObjectValues",
    // Not in Rust's std.
    "trait Selectable",
    "struct SelectHandle",
    "struct Select",
    "fn Select::new",
    "fn Select::recv",
    "fn Select::remove",
    "fn Select::wait",
    "fn Select::wait_timeout",
    "fn Select::try_wait",
    "struct CancelToken",
    "struct Registration",
    "fn CancelToken::new",
    "fn CancelToken::is_cancelled",
    "fn CancelToken::cancel",
    "fn CancelToken::child",
    "fn CancelToken::on_cancel",
    "fn CancelToken::wait",
    "fn CancelToken::wait_timeout",
    "fn CancelToken::sleep",
    "fn CancelToken::cancel_after",
    "fn Registration::detach",
    "struct Semaphore",
    "struct Permit",
    "fn Semaphore::new",
    "fn Semaphore::acquire",
    "fn Semaphore::try_acquire",
    "fn Semaphore::acquire_timeout",
    "fn Semaphore::set_permits",
    "fn Semaphore::available_permits",
    // Not in Rust's std.
    "fn write_atomic",
    "fn write_atomic_mode",
    // `write_atomic`'s options (`fsync(false)`), as rare as it.
    "struct AtomicOptions",
    "fn AtomicOptions",
    "fn SystemTime::unix_seconds",
    "fn Formatter::set_width",
    "fn Formatter::set_precision",
    "fn Formatter::take_precision",
    "fn Formatter::reserve",
    "fn Formatter::write_literal",
    "fn Formatter::write_byte",
    "fn Formatter::finish",
    "fn int_text",
    "fn uint_text",
    "fn int128_text",
    "fn uint128_text",
    "fn float_text",
    "fn debug_text",
    "fn char_text",
    "fn Arguments::template",
    "fn Ipv4Addr::is_unspecified",
    "fn Ipv4Addr::is_link_local",
    "fn Ipv4Addr::is_multicast",
    "fn Ipv4Addr::is_broadcast",
    "fn Ipv4Addr::is_documentation",
    "fn Ipv4Addr::is_shared",
    "fn Ipv4Addr::is_benchmarking",
    "fn Ipv4Addr::is_reserved",
    "fn Ipv4Addr::is_global",
    "fn Ipv6Addr::is_unspecified",
    "fn Ipv6Addr::is_multicast",
    "fn Ipv6Addr::is_unique_local",
    "fn Ipv6Addr::is_unicast_link_local",
    "fn Ipv6Addr::is_documentation",
    "fn Ipv6Addr::is_global",
    "fn Ipv6Addr::to_ipv4_mapped",
    "fn Ipv6Addr::to_ipv4_compatible",
    "fn IpAddr::is_global",
    "fn IpAddr::is_unspecified",
    "fn IpAddr::is_multicast",
    "fn IpAddr::to_ipv4_mapped",
    "fn SocketAddr::is_ipv4",
    "fn SocketAddr::is_ipv6",
    "fn TcpListener::fd",
    "fn TcpListener::bind_addr",
    "fn TcpListener::accept_timeout",
    "fn TcpListener::set_nonblocking",
    "fn TcpStream::fd",
    "fn TcpStream::connect_addr",
    "fn TcpStream::nodelay",
    "fn TcpStream::set_nodelay",
    "fn TcpStream::peek",
    "fn TcpStream::try_clone",
    "fn TcpStream::set_nonblocking",
    "fn TcpStream::set_write_timeout",
    // shiba-own, for a connect another thread can cancel.
    "fn TcpStream::begin_connect",
    "fn TcpStream::finish_connect",
    "fn UdpSocket::fd",
    "fn UdpSocket::send_to_addr",
    "fn UdpSocket::join_multicast_v4",
    "fn UdpSocket::set_broadcast",
    "fn UdpSocket::set_multicast_loop_v4",
    "fn UdpSocket::set_read_timeout",
    "fn OpenOptions::mode",
    "fn OpenOptions::nofollow",
    "fn OpenOptions::create_new",
    "fn File::create_new",
    "fn File::options",
    "fn File::fd",
    "fn File::lock",
    "fn File::try_lock",
    "fn File::lock_shared",
    "fn File::unlock",
    "fn File::sync_data",
    "fn File::set_modified",
    "fn set_umask",
    "fn Permissions::mode",
    "fn Permissions::from_mode",
    "fn Metadata::mode",
    "fn Metadata::dev",
    "fn Metadata::ino",
    "fn Metadata::nlink",
    "fn Metadata::uid",
    "fn Metadata::gid",
    "fn Metadata::blocks",
    "fn Metadata::accessed",
    "fn Metadata::created",
    "fn DirEntry::path_os",
    "fn DirEntry::file_name_os",
    "fn create_dir_with_mode",
    "fn rename_noreplace",
    "fn hard_link",
    "fn available_space",
    "fn set_modified",
    "fn Duration::from_micros",
    "fn Duration::from_nanos",
    "fn Duration::subsec_micros",
    "fn Duration::subsec_millis",
    "fn Duration::as_micros",
    "fn Duration::checked_add",
    "fn Duration::checked_sub",
    "fn SystemTime::unix_epoch",
    "fn DateTime::from_unix",
    "fn DateTime::offset_seconds",
    "fn DateTime::ordinal",
    "fn ChildStdin::fd",
    "fn ChildStdout::fd",
    "fn ChildStderr::fd",
    "fn ChildStdout::read_timeout",
    "fn ChildStderr::read_timeout",
    "fn Child::signal_group",
    "fn Command::arg_os",
    "fn Command::env_clear",
    "fn Command::process_group",
    "fn Number::from_i64",
    "fn Number::from_u64",
    "fn Number::from_f64",
    "fn Number::as_u64",
    "fn Number::is_i64",
    "fn Number::is_u64",
    "fn Number::is_f64",
    "fn Value::as_u64",
    "fn Value::get_u64",
    "fn Value::uint",
    "fn Object::merge",
    "fn JsonError::column",
    "fn Mutex<T>::is_poisoned",
    "fn Mutex<T>::get_mut",
    "fn MutexGuard<'a, T>::value_mut",
    "fn RwLock<T>::get_mut",
    "fn RwLockWriteGuard<'a, T>::value_mut",
    "fn Once::is_completed",
    "fn SendError<T>::into_inner",
    "fn Error::from_code",
    "fn Error::from_net_code",
    "fn Error::from_raw_os_error",
    "fn Stdin::fd",
    "fn BufReader<R>::into_inner",
    "fn Value::pointer",
    "fn File::write_at",
    "fn symlink_metadata",
    "fn Duration::is_zero",
    "fn Mutex<T>::try_lock",
    "fn Arc<T>::ptr_eq",
    "fn member",
    "fn member_opt",
    "fn read_field",
    "fn read_field_or_default",
    "fn require_field",
    "fn check_unknown",
    "fn element",
    "fn JsonError::of",
    "fn JsonError::at",
    "fn print",
    "fn eprint",
    "fn eprintln",
    "fn i64::to_ne_bytes",
    "fn i64::from_ne_bytes",
    "fn i64::swap_bytes",
    "fn i64::to_be",
    "fn i64::from_be",
    "fn Command::stderr_to_stdout",
    "fn Permissions::readonly",
    "fn Permissions::set_readonly",
    "fn set_permissions",
    "fn Metadata::permissions",
    "fn Receiver<T>::recv_timeout",
    "fn Condvar::wait_timeout",
    "fn Error::last_os_error",
    "fn Error::raw_os_error",
    // `match` on a `String` lowers to it.
    "fn string_equal_str",
    // shiba's own, but rare or internal.
    "fn i64::bit_and",
    "fn i64::bit_or",
    "fn i64::bit_xor",
    "fn i64::bit_not",
    "fn i64::shl",
    "fn i64::shr",
    "struct StrMarker",
    "fn no_such_test",
    "fn test_returned",
    "fn str::slice_from",
    "fn str::slice_range",
    "fn ascii_byte",
    "trait Pattern",
    "trait AsStr",
    "trait StringPart",
    "fn Vec<T>::from_elem",
    "fn str_equal",
    "fn bytes_equal",
    "trait SliceRange",
    "trait Concat",
    "fn Once<T>::new",
    "trait RangeStep",
    "trait IntoVec",
    "trait IterExt",
    "trait IterRefExt",
    "trait IterCloneExt",
    "trait IterBackExt",
    "trait IterExactBackExt",
    "trait TryOutput",
    "trait IterPairExt",
    "fn Formatter::new",
    "fn Formatter::set_spec",
    "fn Formatter::clear_spec",
    "fn Formatter::pad",
    "fn Formatter::set_radix",
    "fn Formatter::set_zero",
    "fn Formatter::write_number",
    "fn Formatter::debug_entry",
    "fn Formatter::debug_close",
    "fn Formatter::write_debug",
    "fn Formatter::write_display",
    "struct Arguments",
    "fn Arguments::new",
    "fn Arguments::values",
    "fn stdin_is_terminal",
    "fn stdout_is_terminal",
    "fn stderr_is_terminal",
    "fn Stdout::fd",
    "fn Stderr::fd",
    "fn stdout_fd",
    "fn stderr_fd",
    "fn write_bytes",
    "fn user_id_of_name",
    "fn group_id_of_name",
    "fn File::mmap",
    "struct Mmap",
    "fn Mmap::as_slice",
    "fn Mmap::len",
    "fn is_executable",
    "fn Metadata::is_fifo",
    "fn Metadata::is_socket",
    "fn Metadata::is_block_device",
    "fn Metadata::is_char_device",
    "fn Metadata::changed",
    "enum EventKind",
    "struct Event",
    "struct Watcher",
    "fn Watcher::new",
    "fn Watcher::recv",
    "fn Watcher::recv_timeout",
    "fn Watcher::try_recv",
    "fn kill_group",
    "fn Command::new_os",
    "fn Child::signal",
    "trait AsBytes",
    "trait IntConvert",
    "fn report_main",
    "enum NumberRepr",
    "struct ObjectIter",
    "trait IntoValue",
    "fn pretty",
    "struct Writer",
    "fn Writer::new",
    "fn Writer::with_capacity",
    "fn Writer::into_string",
    "fn Writer::begin_object",
    "fn Writer::end_object",
    "fn Writer::begin_array",
    "fn Writer::end_array",
    "fn Writer::key",
    "fn Writer::string",
    "fn Writer::value",
    "fn MutexGuard<'a, T>::value",
    "fn MutexGuard<'a, T>::unwrap",
    "fn MutexGuard<'a, T>::expect",
    "fn RwLockReadGuard<'a, T>::value",
    "fn RwLockReadGuard<'a, T>::unwrap",
    "fn RwLockReadGuard<'a, T>::expect",
    "fn RwLockWriteGuard<'a, T>::value",
    "fn RwLockWriteGuard<'a, T>::unwrap",
    "fn RwLockWriteGuard<'a, T>::expect",
    "fn Arc<T>::get",
    "fn TrySendError<T>::is_full",
    "struct Notify",
    "fn Notify::new",
    "fn Notify::notify_one",
    "fn Notify::notify_waiters",
    "fn Notify::notified",
    "fn Notify::notified_timeout",
];
/// `(owner, base)`: an `owner` method is listed only when `base` has no
/// method of that name.
pub const LEAN_MIRRORS: [(&str, &str); 2] = [("String", "str"), ("Vec<T>", "[T]")];

/// The whole primer: [`PROSE`] followed by the std surface of `std_dir`,
/// returned with that surface for a caller that prints it separately.
pub fn text(std_dir: &Path) -> Result<(String, String), String> {
    let surface = std_surface(std_dir)?;
    Ok((format!("{PROSE}\n{surface}"), surface))
}

/// The signatures of every [`LEAN_MODULES`] module, filtered and joined.
pub fn std_surface(std_dir: &Path) -> Result<String, String> {
    Ok(lean_api(&raw_signatures(std_dir)?))
}

/// Every [`LEAN_MODULES`] module's signatures, before [`lean_api`] drops any.
pub fn raw_signatures(std_dir: &Path) -> Result<Vec<(&'static str, String)>, String> {
    let mut sources = SourceMap::new();
    let mut modules = Vec::new();
    for module in LEAN_MODULES {
        // `sync` is a directory module, every other one a file.
        let mut path = std_dir.join("src").join(format!("{module}.shiba"));
        if !path.is_file() {
            path = std_dir.join("src").join(module).join("mod.shiba");
        }
        let text = fs::read_to_string(&path).map_err(|why| format!("{}: {why}", path.display()))?;
        let id = sources.add_file(&path, text);
        let mut sink = ErrorSink::new();
        let tokens = tokenize(id, sources.text(id), &mut sink);
        let file = parse_file(id, sources.text(id), &tokens, &mut sink);
        if sink.has_errors() {
            return Err(format!("{}: does not parse", path.display()));
        }
        let mut out = String::new();
        for signature in signatures(&file, &sources) {
            out.push_str(&signature.text);
            out.push('\n');
        }
        modules.push((module, out));
    }
    Ok(modules)
}

/// The section `shibac primer --print-claude-md` prints, for a project's
/// `CLAUDE.md` and `AGENTS.md`.
#[must_use]
pub fn claude_md() -> String {
    "## shiba\n\nThis project is written in shiba. Run `shibac primer` before writing any\nshiba source: it prints the rules that differ from Rust and the std surface. Then check with\n`shibac check --json`, apply every certain fix with `shibac fix`, and read\n`shibac explain <CODE>` for a code that remains.\n\nFind an API before grepping std source:\n- `shibac api std::fs` lists a module's signatures; add `--item read_to_string` for one item, `--docs` for docs.\n- `shibac map` indexes this package's modules, signatures and tests.\n- `shibac explain <CODE>` explains a diagnostic.\n- Rust spellings (`format!(`, `vec![`, `;`) compile but `shibac fmt` rewrites them; write the canonical form.\n".to_string()
}

/// The method name of a `pub fn <owner>::<name>` (or `pub const fn`) line.
fn method_of<'a>(line: &'a str, owner: &str) -> Option<&'a str> {
    let rest = line
        .strip_prefix("pub fn ")
        .or_else(|| line.strip_prefix("pub const fn "))?
        .strip_prefix(owner)?;
    let rest = rest.strip_prefix("::")?;
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

/// The name an index line gives a `line`: a type's, or a free function's.
fn index_name(line: &str) -> Option<&str> {
    let line = line.strip_prefix("pub ").unwrap_or(line);
    let line = line.strip_prefix("const ").unwrap_or(line);
    let (kind, rest) = line.split_once(' ')?;
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    let free = kind == "fn" && !rest[end..].starts_with("::") && !rest[end..].starts_with('<')
        || kind == "fn" && rest[end..].starts_with('<') && !rest[..rest.find('(')?].contains("::");
    (matches!(kind, "struct" | "enum" | "trait" | "type") || free).then_some(&rest[..end])
}

/// `(owner, name)` of a tier-2 prefix: `fn Mutex<T>::lock` is `("Mutex",
/// "lock")`, a free `fn read` in `module` is `(module, "read")`.
fn shaped_parts<'a>(prefix: &'a str, module: &'a str) -> (&'a str, &'a str) {
    let item = prefix.strip_prefix("fn ").unwrap_or(prefix);
    match item.rsplit_once("::") {
        Some((owner, name)) if owner.starts_with('[') => (owner, name),
        Some((owner, name)) => (owner.split('<').next().unwrap_or(owner), name),
        None => (module, item),
    }
}

/// Joins per-module signatures under `// std::<m>` lines in three tiers:
/// signatures, `Type: a, b` rows for [`RUST_SHAPED`] items, and one index
/// line per [`LEAN_INDEX`] module. Without [`LEAN_PRIM_DROP`] methods,
/// [`LEAN_MIRRORS`] repeats, [`LEAN_OMIT`] and [`AS_RUST`] items.
#[must_use]
pub fn lean_api(modules: &[(&str, String)]) -> String {
    let all: Vec<&str> = modules.iter().flat_map(|(_, t)| t.lines()).collect();
    let mirrored = |line: &str| {
        LEAN_MIRRORS.iter().any(|(owner, base)| {
            method_of(line, owner)
                .is_some_and(|n| all.iter().any(|l| method_of(l, base) == Some(n)))
        })
    };
    let rust = as_rust();
    let shaped = rust_shaped();
    let omitted = |line: &str| LEAN_OMIT.iter().any(|o| names_item(line, o));
    let dropped = |module: &str, line: &str| {
        LEAN_PRIM_DROP.iter().any(|t| method_of(line, t).is_some())
            || omitted(line)
            || rust
                .iter()
                .any(|(m, prefix)| *m == module && names_item(line, prefix))
    };
    let mut out = LEAN_NOTE.to_string();
    for (m, text) in modules {
        if LEAN_INDEX.contains(m) {
            let mut names: Vec<&str> = Vec::new();
            for name in text.lines().filter(|l| !omitted(l)).filter_map(index_name) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            out += &format!("// std::{m}: {}\n", names.join(", "));
            continue;
        }
        out += &format!("// std::{m}\n");
        if *m == "prim" {
            out += LEAN_PRIM_NOTE;
        }
        let mut rows: Vec<(&str, Vec<&str>)> = Vec::new();
        let mut signatures = String::new();
        for line in text.lines().filter(|l| !mirrored(l) && !dropped(m, l)) {
            let row = shaped
                .iter()
                .find(|(sm, prefix)| sm == m && names_item(line, prefix));
            if let Some((_, prefix)) = row {
                let (owner, name) = shaped_parts(prefix, m);
                match rows.iter_mut().find(|(o, _)| *o == owner) {
                    Some((_, names)) => names.push(name),
                    None => rows.push((owner, vec![name])),
                }
                continue;
            }
            signatures += line.strip_prefix("pub ").unwrap_or(line);
            signatures.push('\n');
        }
        for (owner, names) in rows {
            out += &format!("{owner}: {}\n", names.join(", "));
        }
        out += &signatures;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(t: &str) -> String {
        t.to_string()
    }

    #[test]
    fn lean_api_drops_repeats() {
        let api = lean_api(&[
            (
                "prim",
                text_of("pub fn i64::abs(self) -> i64\npub fn i64::lead(self, n: u32) -> i64\npub fn i32::lead(self, n: u32) -> i32\n"),
            ),
            (
                "str",
                text_of("pub fn str::len(&self) -> usize\npub fn str::trail(&self) -> Option<&str>\npub fn str::parse<F>(&self) -> F\n"),
            ),
            (
                "string",
                text_of(
                    "pub struct String\npub fn String::trail(&self) -> Option<&str>\npub fn String::extra(&mut self)\n",
                ),
            ),
            ("num", text_of("pub enum ParseError\npub fn ParseError::custom(m: &str)\n")),
        ]);
        assert!(api.contains("// std::prim\n// Other"), "{api}");
        assert!(api.starts_with("// Left out"), "{api}");
        assert!(
            api.contains("fn i64::lead(") && !api.contains("i32::lead"),
            "{api}"
        );
        assert!(
            api.contains("fn str::trail(") && !api.contains("String::trail"),
            "{api}"
        );
        assert!(api.contains("fn String::extra("), "{api}");
        // Rust's own are left out (`primer_as_rust.txt`).
        assert!(
            !api.contains("i64::abs") && !api.contains("str::len"),
            "{api}"
        );
        // Tier 2 is a name row, tier 3 an index line.
        assert!(
            api.contains("\nstr: parse\n") && !api.contains("fn str::parse"),
            "{api}"
        );
        assert!(api.contains("\n// std::num: ParseError\n"), "{api}");
    }

    #[test]
    fn the_prose_is_small_and_states_the_rules() {
        assert!(PROSE.len() < 2_600, "{}", PROSE.len());
        for rule in [
            "A statement ends at the newline",
            "need parentheses",
            "Rust's spellings",
            "shibac fix",
        ] {
            assert!(PROSE.contains(rule), "{rule}");
        }
    }

    #[test]
    fn the_claude_section_points_at_the_primer() {
        assert!(claude_md().contains("shibac primer"));
    }

    /// The surface names only what std has, and every std module is either
    /// shown or left out with a reason. A rename in std would otherwise delete
    /// an item from the surface a model is shown, silently.
    #[test]
    fn the_lean_surface_names_only_what_std_has() {
        let std_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
        let modules = raw_signatures(&std_dir).expect("std parses");
        let all: Vec<&str> = modules.iter().flat_map(|(_, text)| text.lines()).collect();
        for prefix in LEAN_OMIT {
            let matched = all.iter().any(|line| names_item(line, prefix));
            assert!(
                matched,
                "`LEAN_OMIT` has `{prefix}`, which std no longer has"
            );
        }
        let rust = as_rust();
        assert!(rust.len() > 400, "`primer_as_rust.txt` did not parse");
        for (index, (module, prefix)) in rust.iter().enumerate() {
            let text = modules.iter().find(|(name, _)| name == module);
            let matched =
                text.is_some_and(|(_, text)| text.lines().any(|line| names_item(line, prefix)));
            assert!(
                matched,
                "`primer_as_rust.txt` has `{prefix}` under `[{module}]`, which std::{module} no longer has"
            );
            assert!(
                !rust[..index].contains(&(*module, *prefix)),
                "`primer_as_rust.txt` lists `{prefix}` under `[{module}]` twice"
            );
            assert!(
                !LEAN_OMIT.contains(prefix),
                "`{prefix}` is in both `LEAN_OMIT` and `primer_as_rust.txt`"
            );
        }
        let shaped = rust_shaped();
        assert!(shaped.len() > 50, "`primer_rust_shaped.txt` did not parse");
        for (index, (module, prefix)) in shaped.iter().enumerate() {
            let text = modules.iter().find(|(name, _)| name == module);
            let matched =
                text.is_some_and(|(_, text)| text.lines().any(|line| names_item(line, prefix)));
            assert!(
                matched,
                "`primer_rust_shaped.txt` has `{prefix}` under `[{module}]`, which std::{module} no longer has"
            );
            assert!(
                !shaped[..index].contains(&(*module, *prefix)),
                "`primer_rust_shaped.txt` lists `{prefix}` under `[{module}]` twice"
            );
            assert!(
                !LEAN_OMIT.contains(prefix) && !rust.contains(&(*module, *prefix)),
                "`{prefix}` is in `primer_rust_shaped.txt` and `LEAN_OMIT` or `primer_as_rust.txt`"
            );
            assert!(
                !LEAN_INDEX.contains(module),
                "`[{module}]` in `primer_rust_shaped.txt` is an index module"
            );
        }
        // Every tier-2 item reaches the surface as a `Type: a, b` row.
        let surface = lean_api(&modules);
        for (module, prefix) in &shaped {
            let (owner, name) = shaped_parts(prefix, module);
            let listed = surface.lines().any(|line| {
                line.strip_prefix(owner)
                    .and_then(|r| r.strip_prefix(": "))
                    .is_some_and(|r| r.split(", ").any(|n| n == name))
            });
            assert!(listed, "`{prefix}` is not in a `{owner}:` row");
        }
        for module in LEAN_INDEX {
            assert!(
                LEAN_MODULES.contains(&module),
                "index `{module}` is not listed"
            );
        }
        let src = std_dir.join("src");
        let mut names: Vec<String> = fs::read_dir(&src)
            .expect("std/src")
            .map(|entry| {
                entry
                    .expect("entry")
                    .path()
                    .file_stem()
                    .expect("a name")
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        names.sort();
        for name in &names {
            assert!(
                LEAN_MODULES.contains(&name.as_str())
                    || LEAN_DROP.iter().any(|(module, _)| *module == name.as_str()),
                "std::{name} is in neither `LEAN_MODULES` nor `LEAN_DROP`"
            );
        }
        for &(module, _) in &LEAN_DROP {
            assert!(
                !LEAN_MODULES.contains(&module),
                "`{module}` is both listed and dropped"
            );
            assert!(
                src.join(format!("{module}.shiba")).exists() || src.join(module).is_dir(),
                "`LEAN_DROP` has `{module}`, which std does not have"
            );
        }
    }
}
