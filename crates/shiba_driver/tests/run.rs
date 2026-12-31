//! The `tests/run` runner: every fixture is built, run, and must print the
//! `//! stdout:` block at its top and exit with the `//! exit:` code.
//!
//! ```text
//! //! stdout:
//! //! hi
//! //! exit: 0
//! ```
//!
//! An optional `//! args: a b c` line passes those arguments to the program and
//! `//! env: NAME=VALUE …` sets its environment; `//! stderr: TEXT` requires
//! TEXT in the last run's stderr; `//! memory: 6` lets it hold 6 GiB, not 1; `//! repeat: 2` runs it twice
//! and requires both runs to print the same thing. `//! release` builds it
//! optimized.
//!
//! A fixture that aborts, as at a stack overflow, exits by signal, so its
//! `//! exit:` is the shell's `128 + signal` (134 for `SIGABRT`). A panic's is
//! 101; on wasm32-wasip1 a panic aborts, as Rust's does.
//! A `//~ P0001` marker requires that code in the panic record; `//~ P0001
//! here` also requires the record to point at the marker's line.
//!
//! With `--features llvm`, every fixture is also built for `wasm32-wasip1` and
//! run under `node` (skipped when wasi-sdk or node is missing).
//! `//! wasm: skip <reason>` leaves a fixture out of that run; the reason says
//! why it cannot pass there (threads, net, process spawning, C imports, ...).
//!
//! `SHIBA_FIXTURE=array_empty,vec_push` limits the run to the fixtures with
//! those stems (a name no fixture has selects every stem containing it); one that
//! matches nothing is an error, not a green 0 of 0. `SHIBA_BLESS=1` rewrites
//! each fixture's `//! stdout:` block and `//! exit:` line from what it really
//! printed, printing every file it changed; CI never sets it.

use crate::fixture_cache::Cache;
use crate::pool;

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use shiba_driver::{Emit, Options, PackageSource, Profile, Session, StdCache};

/// One fixture's expectations.
use crate::fixture_header::{header, Expect, MEMORY_GIB};

/// The fixtures to run, sorted.
fn all_fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/run");
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|why| panic!("{}: {why}", dir.display()))
        .map(|entry| entry.expect("read the directory").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "shiba"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "{} holds no fixture", dir.display());
    assert!(
        paths.len() >= MIN_FIXTURES,
        "{} holds {} fixtures, fewer than the {MIN_FIXTURES} that ran when this floor was set: \
         a deleted fixture is not a passing one",
        dir.display(),
        paths.len()
    );
    paths
}

fn fixtures() -> Vec<PathBuf> {
    pool::select_anywhere(
        all_fixtures(),
        std::env::var("SHIBA_FIXTURE").ok().as_deref(),
    )
}

#[test]
fn the_fixture_filter_selects_by_substring_and_rejects_a_miss() {
    if crate::pool::filtered() {
        return;
    }
    let paths: Vec<PathBuf> = ["array_empty", "array_index", "vec_push"]
        .iter()
        .map(|stem| PathBuf::from(format!("tests/run/{stem}.shiba")))
        .collect();
    let stems = |picked: Vec<PathBuf>| -> Vec<String> {
        picked
            .iter()
            .map(|path| {
                path.file_stem()
                    .expect("a stem")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    };
    assert_eq!(
        stems(pool::select(paths.clone(), None)),
        ["array_empty", "array_index", "vec_push"]
    );
    assert_eq!(
        stems(pool::select(paths.clone(), Some("array"))),
        ["array_empty", "array_index"]
    );
    assert_eq!(
        stems(pool::select(paths.clone(), Some("empty, push"))),
        ["array_empty", "vec_push"]
    );
    // A whole stem is that fixture, not every one containing it.
    let watch: Vec<PathBuf> = ["fs_watch", "fs_watch_overflow", "vec_push"]
        .iter()
        .map(|stem| PathBuf::from(format!("{stem}.shiba")))
        .collect();
    assert_eq!(
        stems(pool::select(watch.clone(), Some("fs_watch"))),
        ["fs_watch"]
    );
    assert_eq!(
        stems(pool::select(watch.clone(), Some("fs_watch, push"))),
        ["fs_watch", "vec_push"]
    );
    assert_eq!(
        stems(pool::select(watch, Some("fs_wat"))),
        ["fs_watch", "fs_watch_overflow"]
    );
    let miss = std::panic::catch_unwind(|| pool::select(paths, Some("aray_empty")))
        .expect_err("a name matching nothing is an error");
    let message = miss.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(message.contains("closest"), "{message}");
    assert!(message.contains("array_empty"), "{message}");
}

/// The fixture count at v0.7. It may grow; losing fixtures is what this catches.
const MIN_FIXTURES: usize = 349;

/// The fixtures marked `//! wasm: skip` at v0.7. A new skip is a decision, not a
/// silent subtraction from the wasm differential. v0.11's `net_socket_addrs`
/// is the 49th: `std::net` is a `P0007` stub on wasm32-wasip1. `time_dst` is
/// the 50th: wasi has no zoneinfo, so a local reading has no offset there.
/// `exec_bytes` is the 51st: `arg_os` is a `P0007` stub on wasm32-wasip1.
/// `closure_inferred` (`thread::spawn`) and `std_small_gaps`
/// (`process::kill`) are the 52nd and 53rd: both are `P0007` stubs there.
/// `command_args_strings` is the 54th: it spawns a process.
/// `net_poller` is the 55th: `std::net` again.
/// `net_server`, `net_send_file`, `thread_pool` and `thread_pool_panic` are
/// the 56th to 59th. `rust_std_names` is the 60th: `mpsc` across a spawn.
/// `net_server_handler_panic`, its `_unwind` twin, `thread_pool_job_panic_unwind`
/// and `rust_env_var` are the 61st to 64th. `pool_panic_keeps_workers` and its
/// `_unwind` twin are the 65th and 66th, `broadcast_notify` the 67th.
/// `main` already had one more skip than its 64, and `alloc_large_blocks`
/// uses threads: 69 in all. `fs_watch` is the 70th,
/// `fs_watch_overflow` the 71st, `atomic_fetch_min_max` the 72nd,
/// `method_receiver_decided_by_collect` the 73rd. `sync_select`,
/// `sync_cancel_token` and `sync_semaphore` are the 75th to 77th,
/// `closure_capture_moves_pool` the 78th, `boxed_fn_rebox` (a
/// `Pool`) the 79th, `net_begin_connect` the 80th,
/// `unwind_closure_inference` (no catch point on wasm) the 81st,
/// `assert_lazy_message` (threads) the 82nd, the three
/// `unwind_analysis_paths*` (threads) and `unwind_analysis_catch`
/// (no catch point) the 86th. `fs_dir_open` and `fs_dir_at` (
/// no `openat` on wasm32-wasip1) the 87th and 88th. `process_spawn_pty` and
/// `process_pty_master` (no pty on wasm32-wasip1) the 89th and 90th.
/// `stack_overflow_main` and `stack_overflow_thread` (no signals on
/// wasm32-wasip1) the 91st and 92nd. `unwind_partly_moved_enum` (no
/// catch point on wasm) the 93rd. `fs_remove_dir_all_link` and
/// `fs_remove_dir_all_race` (no `openat` on wasm32-wasip1, and threads)
/// the 94th and 95th. `fs_remove_dir_all_deep` (the same `openat` gap)
/// the 96th. `redirect_fd` (`io::redirect_fd` is `ENOTSUP` where there
/// is no `dup2`) the 97th. `io_tty` (no pty and no termios on
/// wasm32-wasip1) the 98th. `lazy_lock_closure_static` (a spawned
/// watchdog) the 99th. `paused_clock_child` (spawns processes) the 100th.
/// `impl_trait_send_leak_ok` (threads), `str_repeat_capacity_overflow`
/// (threads) and `sort_pdq_merge` (no catch point) the 101st-103rd.
/// `nul_in_names` (spawns processes) the 104th. `sort_stable_quick`
/// (no catch point) the 105th. `impl_trait_static_leak_ok` (threads)
/// the 106th. `std_debug_handles` (processes and sockets) the 107th.
/// `system_time_before_epoch` (`set_modified` is unsupported on
/// wasm32-wasip1) the 108th. `box_deref_unwind` (threads) the 109th.
/// `panic_catch_seam_fn` (no catch point on wasm) the 110th.
/// `process_batch_program` (spawns processes) the 111th, `process_creation_flags`
/// (spawns processes) the 112th, and five more `net_*` fixtures (networking)
/// the 113th-117th. `size_bound_unwind` (no catch point) the
/// 118th. `io_sys_port_rust` (sockets, processes, threads) the 119th.
/// `impl_trait_static_bound` (threads) the 120th.
/// `cancel_is_not_a_panic` and `resume_unwind_is_quiet` (threads, no catch
/// point), `catch_in_a_drop_keeps_the_panic` (no catch point),
/// `println_lines_of_threads` (threads, processes), `scope_given_to_a_helper`,
/// `threads_reuse_small_blocks` and `closure_shares_its_captures` (threads)
/// the 121st-127th. `condvar_result_waits`, `shared_slices`,
/// `sync_rwlock_writer_gets_in`, `std_rust_spellings` (threads),
/// `std_rust_values` (networking) and `let_extends_branches` (no catch point)
/// the 128th-133rd. `commands_take_paths` (spawns processes) the 134th.
/// `sync_rwlock_reader_gets_in` (threads) the 135th,
/// `closure_clone_captures` (a panic ends the process) the 136th,
/// `thread_takes_borrow_of_static` (threads) and a panic in `Vec::retain` the 137th and 138th,
/// `json_from_value_fitted` (no catch point) the 139th,
/// `boxed_function_with_a_caller` (a panic ends the process) the 140th,
/// `panic_message_static_str` and `lock_into_inner_result` (no catch point) the 141st and 142nd.
/// `let_else_extends`, `let_drop_order` and `panic_drops_ok` (no catch point) the 143rd-145th.
/// `drop_replaced` (no catch point) the 146th, `net_poller_no_wait` the 147th.
/// `unwind_nested_enum_parts` and `unwind_saved_registers` (no catch point) the 148th and 149th.
/// `unwind_assign_partly_moved` (no catch point) the 150th.
/// `open_types_from_impls` (networking) the 151st, `large_block_grow` (threads) the 153rd.
/// `unix_file_ext` (temporary files) the 154th.
/// `panic_in_drop_exit`, `panic_in_drop_while_unwinding` (a panic drops nothing),
/// `panic_exit_handler_locks` (threads, no exit handler) the 155th-157th.
/// `lock_leaked_and_caught` and `once_owned_by_unwound_frame` (no catch point) the 158th and 159th.
/// `panic_drops_moved_operands` (no catch point) the 160th.
/// `panic_drops_hidden_ok` (no catch point) the 161st, `process_die_raw` (no pty) the 162nd.
#[cfg(feature = "llvm")]
const MAX_WASM_SKIP: usize = 163;

/// Fixtures whose spawned thread panics under the default `panic = "abort"`,
/// which drops nothing in its frames (SPEC §5): what they held is not a leak
/// the gate is for. With `//! panic: unwind` such a fixture is checked.
const KNOWN_LEAKS: &[&str] = &["thread_scope_reraise.shiba", "thread_pool_panic.shiba"];

/// Fixtures that leak on purpose, which `LeakSanitizer` sees and `leaks` does not:
/// `Box::leak`, `mem::forget`, and `Panic::downcast_ref::<&str>`, which leaks the text.
const MEANT_LEAKS: &[&str] = &[
    "borrows_through_a_box.shiba",
    "const_ranges.shiba",
    "nll_cursor.shiba",
    "panic_catch_seam_fn.shiba",
    "panic_message_static_str.shiba",
    "unwind_containers.shiba",
];

/// With `SHIBA_LEAKS=1`: a fixture that exits must have freed every block it
/// allocated. A program that aborts or panics reports nothing. macOS uses `leaks`; others
/// use `LeakSanitizer`, which needs `SHIBA_SANITIZE=1`. Both scan
/// conservatively: they can miss a leak, never invent one.
fn leak_check(name: &str, program: &Path, args: &[String], env: &[(String, String)]) {
    if KNOWN_LEAKS.contains(&name) {
        return;
    }
    if !cfg!(target_os = "macos") {
        assert!(
            std::env::var_os("SHIBA_SANITIZE").is_some(),
            "SHIBA_LEAKS needs SHIBA_SANITIZE=1 here"
        );
        if MEANT_LEAKS.contains(&name) {
            return;
        }
        let mut command = Command::new(program);
        command
            .args(args)
            .env("SHIBA_MALLOC", "system")
            .envs(env.iter().map(|(name, value)| (name, value)))
            .env("ASAN_OPTIONS", "detect_leaks=1:allocator_may_return_null=1");
        // `huge_local` holds 3 GB, and the sanitizer's shadow comes on top.
        let report = run_bounded(name, command, fixture_timeout(), Some(8));
        let stderr = String::from_utf8_lossy(&report.stderr);
        assert!(!stderr.contains("LeakSanitizer"), "{name}: {stderr}");
        return;
    }
    let mut command = Command::new("leaks");
    command
        .args(["-q", "--atExit", "--"])
        .arg(program)
        .args(args)
        // Blocks of 32 KiB and more are malloc's, so `leaks` sees them.
        .env("SHIBA_MALLOC", "system")
        .envs(env.iter().map(|(name, value)| (name, value)));
    let report = run_bounded(name, command, fixture_timeout(), None);
    let stdout = String::from_utf8_lossy(&report.stdout);
    let Some(line) = stdout
        .lines()
        .find(|line| line.contains(" total leaked bytes"))
    else {
        return;
    };
    assert!(
        line.contains(": 0 leaks for 0 total leaked bytes"),
        "{name}: {line}\n{stdout}"
    );
}

fn prints_and_exits(shard: usize) {
    let cache = Cache::from_env("debug", false);
    pool::for_each(&pool::shard(fixtures(), shard), |fixture| {
        run_with(fixture, None, false, cache.as_ref());
    });
}

pool::shards!(every_fixture_prints_and_exits_as_documented => prints_and_exits);

/// The differential: both backends must do what the one header documents.
#[cfg(feature = "llvm")]
fn through_llvm(shard: usize) {
    let cache = Cache::from_env("llvm", false);
    pool::for_each(&pool::shard(fixtures(), shard), |fixture| {
        run_with(fixture, Some("off"), false, cache.as_ref());
    });
}

#[cfg(feature = "llvm")]
pool::shards!(every_fixture_behaves_the_same_through_llvm => through_llvm);

/// LTO may delete and inline; it may not change what a program does.
#[cfg(feature = "llvm")]
fn through_llvm_with_lto(shard: usize) {
    let cache = Cache::from_env("lto", false);
    pool::for_each(&pool::shard(fixtures(), shard), |fixture| {
        run_with(fixture, Some("fat"), false, cache.as_ref());
    });
}

#[cfg(feature = "llvm")]
pool::shards!(every_fixture_behaves_the_same_through_llvm_with_lto => through_llvm_with_lto);

/// wasm32-wasip1 under node: every fixture not marked `//! wasm: skip`.
#[cfg(feature = "llvm")]
fn wasm_under_node(shard: usize) {
    if shiba_link::wasi_sdk().is_none() {
        eprintln!("skipped: no wasi-sdk (scripts/fetch-wasi-sdk.sh)");
        return;
    }
    let node = std::env::var_os("SHIBA_NODE").unwrap_or_else(|| "node".into());
    if !Command::new(node)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        eprintln!("skipped: no node");
        return;
    }
    // The cap counts every fixture, also under `SHIBA_FIXTURE`.
    let skips = |fixture: &PathBuf| {
        header(&fs::read_to_string(fixture).expect("read"))
            .wasm_skip
            .is_some()
    };
    let skip: Vec<_> = all_fixtures().into_iter().filter(skips).collect();
    let run: Vec<_> = fixtures().into_iter().filter(|f| !skips(f)).collect();
    eprintln!("wasm: {} run, {} skipped", run.len(), skip.len());
    assert!(
        skip.len() <= MAX_WASM_SKIP,
        "{} fixtures skip wasm, more than the {MAX_WASM_SKIP} this test allows: the differential \
         would shrink without failing",
        skip.len()
    );
    assert!(
        !run.is_empty() || pool::filtered(),
        "every fixture skips wasm"
    );
    let cache = Cache::from_env("wasm", true);
    pool::for_each(&pool::shard(run, shard), |fixture| {
        run_with(fixture, None, true, cache.as_ref());
    });
}

#[cfg(feature = "llvm")]
pool::shards!(every_wasm_fixture_runs_under_node => wasm_under_node);

/// A kept pass skips a fixture until its text or the backend changes.
#[test]
fn the_fixture_cache_skips_a_pass_until_its_input_changes() {
    if crate::pool::filtered() {
        return;
    }
    cache_round(None);
}

#[cfg(feature = "llvm")]
#[test]
fn the_fixture_cache_skips_an_llvm_pass_until_its_input_changes() {
    if crate::pool::filtered() {
        return;
    }
    cache_round(Some("off"));
}

/// Three fixtures, twice, then after an edit and under another identity.
fn cache_round(lto: Option<&str>) {
    let work = tempfile::tempdir().expect("tempdir");
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/run");
    let fixtures: Vec<PathBuf> = ["hello", "panic_index", "string_bytes"]
        .iter()
        .map(|stem| {
            let to = work.path().join(format!("{stem}.shiba"));
            fs::copy(from.join(format!("{stem}.shiba")), &to).expect("copy the fixture");
            to
        })
        .collect();
    let cache = Cache::at(work.path().join("cache"), "test", false).expect("the identity");
    let skipped = |cache: &Cache| -> Vec<bool> {
        fixtures
            .iter()
            .map(|fixture| run_with(fixture, lto, false, Some(cache)))
            .collect()
    };
    assert_eq!(skipped(&cache), [false; 3], "a cold cache runs them");
    assert_eq!(skipped(&cache), [true; 3], "a warm one skips them");
    let text = fs::read_to_string(&fixtures[1]).expect("read");
    fs::write(&fixtures[1], text + "\n// edited\n").expect("edit");
    assert_eq!(skipped(&cache), [true, false, true], "an edited one runs");
    let other = cache.flipped(0);
    assert_eq!(skipped(&other), [false; 3], "another backend runs them");
    assert_eq!(skipped(&other), [true; 3]);
    // A byte of post-gate code (the driver's link) is in the identity.
    let root = work.path().join("root");
    let at = |root: &Path| {
        Cache::from_sources(work.path().join("cache"), "test", false, root).expect("the identity")
    };
    let workspace = from.join("../..");
    for part in crate::fixture_cache::SOURCES {
        copy_tree(&workspace.join(part), &root.join(part));
    }
    assert_eq!(skipped(&at(&root)), [false; 3]);
    assert_eq!(skipped(&at(&root)), [true; 3]);
    let lib = root.join("crates/shiba_driver/src/lib.rs");
    let mut bytes = fs::read(&lib).expect("read lib.rs");
    bytes[0] ^= 1;
    fs::write(&lib, bytes).expect("flip lib.rs");
    assert_eq!(
        skipped(&at(&root)),
        [false; 3],
        "an edited driver runs them"
    );
}

/// Copy a file, or a directory's files, from `from` to `to`.
fn copy_tree(from: &Path, to: &Path) {
    if from.is_dir() {
        for entry in fs::read_dir(from).expect("read the directory") {
            let path = entry.expect("an entry").path();
            copy_tree(&path, &to.join(path.file_name().expect("a name")));
        }
    } else if from.is_file() {
        fs::create_dir_all(to.parent().expect("a parent")).expect("create the directory");
        fs::copy(from, to).expect("copy");
    }
}

/// Copy `include_data` beside the fixture, for a fixture that includes a file.
pub fn stage_data(fixtures: &Path, src: &Path) {
    let data = fixtures.join("include_data");
    if !data.is_dir() {
        return;
    }
    let into = src.join("include_data");
    fs::create_dir_all(&into).expect("create include_data");
    for entry in fs::read_dir(&data).expect("read include_data") {
        let path = entry.expect("an entry").path();
        let name = path.file_name().expect("a name");
        fs::copy(&path, into.join(name)).expect("copy include_data");
    }
}

/// Build one fixture, run it, and compare what it did with its header:
/// through `backend = "llvm"` optimized with this `lto`, if any, or for
/// wasm32-wasip1 under node when `wasm`. With `cache`, a kept pass skips
/// codegen, link and run; whether it did is the answer.
fn run_with(fixture: &Path, lto: Option<&str>, wasm: bool, cache: Option<&Cache>) -> bool {
    let name = fixture.file_name().expect("a file name").to_string_lossy();
    let text = fs::read_to_string(fixture).expect("read the fixture");
    let probe = cache.map(|cache| cache.probe(fixture, &text));
    let expect = header(&text);
    if cfg!(windows) && expect.windows_skip.is_some() {
        return true;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), &text).expect("write the fixture");
    stage_data(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/run")
            .as_path(),
        &src,
    );
    let mut package = PackageSource::load("fixture", dir.path()).expect("load the fixture");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let mut options = Options::default();
    if wasm {
        options.target = "wasm32-wasip1".parse().expect("a triple");
        options.config.target_os = "wasi".to_string();
        options.config.target_arch = "wasm32".to_string();
        options.config.target_env = "p1".to_string();
        options.config.target_pointer_width = "32".to_string();
    }
    // `cfg(panic)` follows the profile, as `shibac` sets it.
    if expect.unwind {
        options.config.panic = "unwind".to_string();
    }
    let release = expect.release || lto.is_some();
    let options = Options {
        root: dir.path().to_path_buf(),
        out_dir: dir.path().join("out"),
        emit: Emit::Exe,
        profile: if release {
            Profile::Release
        } else {
            Profile::Debug
        },
        profile_spec: (lto.is_some()
            || expect.unwind
            || expect.no_overflow_checks
            || expect.target_cpu.is_some())
        .then(|| shiba_pkg::ProfileSpec {
            name: if release { "release" } else { "dev" }.to_string(),
            opt: None,
            panic: expect.unwind.then(|| "unwind".to_string()),
            backend: lto.map(|_| "llvm".to_string()),
            lto: lto.map(str::to_string),
            overflow_checks: expect.no_overflow_checks.then_some(false),
            target_cpu: expect.target_cpu.clone(),
            strip: None,
            deps_opt: None,
        }),
        // Every debug fixture links through per-unit objects.
        incremental: true,
        ..options
    };
    let options = Options {
        profile_spec: if release {
            crate::release_spec(options.profile_spec)
        } else {
            options.profile_spec
        },
        ..options
    };
    let compile = |options: Options| {
        let mut session = Session::new(options);
        session.share_std(StdCache::global());
        let artifacts = session
            .compile_package(&package)
            .unwrap_or_else(|why| panic!("{name}: {why}\n{}", session.render_diagnostics()));
        (artifacts, session.incremental_stats())
    };
    let variant = match (wasm, lto) {
        (true, _) => "wasm32-wasip1 under node".to_string(),
        (false, Some(lto)) => format!("llvm, lto={lto}"),
        (false, None) => "default backend".to_string(),
    };
    let variant = format!("{variant}, {}", if release { "release" } else { "debug" });
    let (mut artifacts, _) = compile(Options {
        gate: probe.as_ref().map(crate::fixture_cache::Probe::gate),
        ..options.clone()
    });
    if probe.as_ref().is_some_and(crate::fixture_cache::Probe::hit) {
        assert!(artifacts.output.is_none(), "{name}: a hit still linked");
        return true;
    }
    if !release && !wasm {
        // Rebuilt unchanged in the same dir: only the last build's
        // reachable bodies are checked, nothing is emitted or linked.
        let reachable = reachable(&dir.path().join("out"));
        let stats;
        (artifacts, stats) = compile(options);
        // An unchanged tree may return the manifest's artifacts without
        // checking anything at all.
        assert!(
            stats.fast_path || (stats.checked <= reachable && stats.skipped + stats.lazy > 0),
            "{name}: {stats:?}, {reachable} reachable"
        );
        assert_eq!(
            (stats.cgus_built, stats.linked),
            (0, false),
            "{name}: {stats:?}"
        );
    }
    let output = artifacts.output.expect("the fixture was linked");
    // The header is the fixture's own, so only the default backend writes it:
    // the llvm and wasm runs would each rewrite it to their own answer.
    let bless = lto.is_none() && !wasm && std::env::var("SHIBA_BLESS").is_ok();
    let mut actual = None;
    let mut last = None;
    for attempt in 1..=expect.repeat {
        let mut command = if wasm {
            shiba_link::wasi_command(&output, dir.path()).expect("the node runner")
        } else {
            Command::new(&output)
        };
        command
            .args(&expect.args)
            .envs(expect.env.iter().map(|(name, value)| (name, value)));
        let child = run_bounded(&name, command, fixture_timeout(), expect.memory);
        let stdout = String::from_utf8_lossy(&child.stdout).to_string();
        // A program that aborts has no exit code: the shell's convention, 128
        // plus the signal, is what its header spells out.
        let exit = crate::ended(&child.status).unwrap_or_else(|signal| 128 + signal);
        let exit = if wasm && exit == 134 && expect.exit == 101 {
            101
        } else {
            exit
        };
        let stderr = String::from_utf8_lossy(&child.stderr);
        if bless {
            actual = Some((stdout, exit));
            last = Some(child);
            continue;
        }
        let report = if expect.stdout != stdout || expect.exit != exit {
            let path = write_report(fixture, &variant, attempt, &expect, &stdout, exit, &stderr);
            format!("; report: {}", path.display())
        } else {
            String::new()
        };
        assert_eq!(
            expect.stdout, stdout,
            "{name}: stdout of run {attempt}; stderr: {stderr}{report}"
        );
        assert_eq!(
            expect.exit, exit,
            "{name}: exit code of run {attempt}; stderr: {stderr}{report}"
        );
        last = Some(child);
    }
    if let Some((stdout, exit)) = actual {
        let rewritten = blessed(&text, &stdout, exit);
        if rewritten != text {
            fs::write(fixture, &rewritten)
                .unwrap_or_else(|why| panic!("{}: {why}", fixture.display()));
            eprintln!("blessed {}", fixture.display());
        }
    }
    if !wasm && std::env::var_os("SHIBA_LEAKS").is_some() {
        // Without `panic = "unwind"` a panic drops nothing.
        if expect.exit != 101 {
            leak_check(&name, &output, &expect.args, &expect.env);
        }
    }
    let child = last.expect("the fixture ran at least once");
    if !bless {
        let stderr = String::from_utf8_lossy(&child.stderr);
        for want in &expect.stderr {
            assert!(
                stderr.contains(want.as_str()),
                "{name} ({variant}): stderr lacks {want}: {stderr}"
            );
        }
    }
    if let Some((code, line)) = marker(&text) {
        let stderr = String::from_utf8_lossy(&child.stderr);
        let mut wants = vec![format!("\"code\":\"{code}\"")];
        if let Some(line) = line {
            wants.push(format!("\"file\":\"src/main.shiba\",\"line\":{line},"));
        }
        for want in wants {
            assert!(
                stderr.contains(&want),
                "{name}: stderr lacks {want}: {stderr}"
            );
        }
    }
    if let Some(probe) = probe.filter(|_| !bless) {
        probe.passed();
    }
    false
}

/// How long one run of a fixture may take before it is killed. Not 120 s:
/// under a full `nextest` run, three shards' `fs_remove_dir_all_race` (10 s
/// alone, 40 s as three copies) and `fs_watch_overflow` (2 s alone) passed it.
/// `SHIBA_FIXTURE_TIMEOUT` (seconds) overrides it.
pub(crate) fn fixture_timeout() -> Duration {
    let secs = std::env::var("SHIBA_FIXTURE_TIMEOUT")
        .ok()
        .and_then(|secs| secs.parse().ok())
        .unwrap_or(600);
    Duration::from_secs(secs)
}

/// `command.output()`, but in its own process group, which is killed at
/// `timeout`: a fixture waiting on a child that never exits fails, naming
/// itself, instead of wedging its shard and the suite with it. So is one that
/// holds over `memory` GiB (`//! memory:`, else [`MEMORY_GIB`]): 21 runaways at once froze the machine.
pub(crate) fn run_bounded(
    name: &str,
    command: Command,
    timeout: Duration,
    memory: Option<u64>,
) -> Output {
    let gib = memory.unwrap_or(MEMORY_GIB);
    let done = shiba_eval::run_within(command, &[], timeout, Some(gib << 30))
        .unwrap_or_else(|why| panic!("{name}: cannot run: {why}"));
    if let Some(held) = done.over_memory {
        panic!(
            "{name}: killed holding {} MiB, over its {gib} GiB limit (a runaway allocation?); \
             `//! memory: <GiB>` in its header raises it",
            held >> 20
        );
    }
    let Some(status) = done.status else {
        let stderr = String::from_utf8_lossy(&done.stderr);
        assert!(
            done.wall < timeout,
            "{name}: still running after {} s, so it and its process group were killed \
             (a wait on a child that never exits? a blocking read?); \
             SHIBA_FIXTURE_TIMEOUT=<s> raises the limit; stderr: {stderr}",
            timeout.as_secs_f64()
        );
        panic!(
            "{name}: exited, but its stdout or stderr was not collected in time; \
             stderr: {stderr}"
        );
    };
    assert!(
        !done.truncated,
        "{name}: printed more than {} bytes",
        shiba_eval::OUTPUT_CAP
    );
    Output {
        status,
        stdout: done.stdout,
        stderr: done.stderr,
    }
}

/// A runaway fixture is killed and named, long before the machine is short of memory.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_fixture_over_its_memory_limit_is_killed() {
    if crate::pool::filtered() {
        return;
    }
    let mut command = Command::new("awk");
    command.arg("BEGIN { s = \"x\"; while (length(s) < 1000000) s = s s; while (1) {} }");
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_bounded("grow.shiba", command, fixture_timeout(), Some(0))
    }))
    .expect_err("a run over its limit fails");
    let message = panic.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(
        message.starts_with("grow.shiba: killed holding"),
        "{message}"
    );
}

// Unix process groups: a Windows run kills the child only, and `sleep`/`kill -0` are
// the shell's (docs/windows.md: Job Objects would give the same guarantee).
#[cfg(unix)]
#[test]
fn a_fixture_past_its_timeout_is_killed_with_its_process_group() {
    if crate::pool::filtered() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("pid");
    // Under load the kill can beat the shell's `echo`; such a run
    // proves nothing, so retry with a doubled timeout until the pid exists.
    // `mv` makes the file appear whole.
    let mut timeout = Duration::from_millis(500);
    let pid = loop {
        let mut command = Command::new("sh");
        command.arg("-c").arg(format!(
            "sleep 60 & echo $! > '{0}.tmp' && mv '{0}.tmp' '{0}'; wait",
            pid_file.display()
        ));
        let start = std::time::Instant::now();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_bounded("hang.shiba", command, timeout, None)
        }))
        .expect_err("a run past its timeout fails");
        assert!(
            start.elapsed() < timeout + Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );
        let message = panic.downcast_ref::<String>().cloned().unwrap_or_default();
        // A sub-second timeout reads as itself, not "0 s".
        let after = format!(
            "hang.shiba: still running after {} s",
            timeout.as_secs_f64()
        );
        assert!(message.contains(&after), "{message}");
        if let Ok(pid) = fs::read_to_string(&pid_file) {
            break pid;
        }
        assert!(
            timeout < Duration::from_secs(30),
            "the shell never wrote its child's pid"
        );
        timeout *= 2;
    };
    // A killed process nobody has reaped yet is a zombie: `kill -0` finds it.
    let alive = || {
        let state = Command::new("ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()
            .expect("run ps");
        let state = String::from_utf8_lossy(&state.stdout);
        !matches!(state.trim().chars().next(), None | Some('Z'))
    };
    let start = std::time::Instant::now();
    while alive() && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!alive(), "the grandchild {} outlived the kill", pid.trim());
}

/// Writes one failed run's report to `$SHIBA_FIXTURE_FAILURES`, or else to the
/// workspace's `target/fixture-failures`, and returns its path.
fn write_report(
    fixture: &Path,
    variant: &str,
    attempt: usize,
    expect: &Expect,
    stdout: &str,
    exit: i32,
    stderr: &str,
) -> PathBuf {
    let dir = std::env::var_os("SHIBA_FIXTURE_FAILURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fixture-failures")
        });
    fs::create_dir_all(&dir).expect("create the failure directory");
    let stem = fixture.file_stem().expect("a file name").to_string_lossy();
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_millis();
    let body = format!(
        "fixture: {stem}\nvariant: {variant}\nattempt: {attempt} of {}\n\n\
         --- expected stdout ---\n{}\n--- actual stdout ---\n{stdout}\n\n\
         --- expected exit: {}\n--- actual exit: {exit}\n\n\
         --- stderr ---\n{stderr}",
        expect.repeat, expect.stdout, expect.exit
    );
    let mut n = 0;
    loop {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let path = dir.join(format!("{stem}-{millis}{suffix}.txt"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(body.as_bytes()).expect("write the report");
                return path;
            }
            Err(why) if why.kind() == ErrorKind::AlreadyExists => n += 1,
            Err(why) => panic!("{}: {why}", path.display()),
        }
    }
}

/// How many body keys the last build into `out` reached.
fn reachable(out: &Path) -> usize {
    let text = fs::read(out.join(".incremental/manifest.json")).expect("a manifest");
    let manifest: serde_json::Value = serde_json::from_slice(&text).expect("json");
    // Instances, not keys: two bodies can share a key (a closure and its
    // owner already do) and a key set would undercount them.
    manifest["reachable_count"]
        .as_u64()
        .expect("reachable_count") as usize
}

/// The panic code of a `//~ Pxxxx` marker, if the fixture has one, and its
/// 1-based line when the marker ends in `here`.
fn marker(text: &str) -> Option<(&str, Option<usize>)> {
    let (at, line) = text
        .lines()
        .enumerate()
        .find_map(|(at, line)| Some((at, line.split_once("//~ ")?.1)))?;
    let mut words = line.split_whitespace();
    let code = words.next()?;
    let here = (words.next() == Some("here")).then_some(at + 1);
    (code.len() == 5 && code.starts_with('P')).then_some((code, here))
}

/// `text` with its `//! stdout:` block and `//! exit:` line replaced by what
/// the program printed, every other header line left where it is.
fn blessed(text: &str, stdout: &str, exit: i32) -> String {
    // A fixture without an `exit:` line expects 0 and gets none.
    let spell_exit = exit != 0 || text.lines().any(|line| line.starts_with("//! exit:"));
    let mut out: Vec<String> = Vec::new();
    let mut placed = false;
    let mut in_stdout = false;
    let mut lines = text.lines();
    for line in lines.by_ref() {
        if !line.starts_with("//!") {
            out.push(line.to_string());
            break;
        }
        let inner = line.strip_prefix("//! ").unwrap_or(&line[3..]);
        if in_stdout && !header_key(inner) {
            continue;
        }
        in_stdout = false;
        if inner == "stdout:" {
            in_stdout = true;
            placed = true;
            push_header(&mut out, stdout, exit, spell_exit);
            continue;
        }
        if inner.starts_with("exit:") {
            continue;
        }
        out.push(line.to_string());
    }
    if !placed {
        let mut head: Vec<String> = Vec::new();
        push_header(&mut head, stdout, exit, spell_exit);
        head.append(&mut out);
        out = head;
    }
    out.extend(lines.map(str::to_string));
    let mut text = out.join("\n");
    text.push('\n');
    text
}

/// The `//! stdout:` block and the `//! exit:` line, as a fixture spells them.
fn push_header(out: &mut Vec<String>, stdout: &str, exit: i32, spell_exit: bool) {
    out.push("//! stdout:".to_string());
    for line in stdout.lines() {
        if line.is_empty() {
            out.push("//!".to_string());
        } else {
            out.push(format!("//! {line}"));
        }
    }
    if spell_exit {
        out.push(format!("//! exit: {exit}"));
    }
}

/// Whether a `//!` line is a header key rather than a line of the `stdout:`
/// block, which is the run of lines that follows it.
fn header_key(rest: &str) -> bool {
    rest == "stdout:"
        || rest == "release"
        || rest == "panic: unwind"
        || rest == "overflow-checks: false"
        || [
            "exit:",
            "args:",
            "env:",
            "repeat:",
            "wasm: skip",
            "target-cpu:",
            "stderr:",
        ]
        .iter()
        .any(|key| rest.starts_with(key))
}

#[test]
fn blessing_rewrites_the_stdout_block_and_the_exit_code() {
    if crate::pool::filtered() {
        return;
    }
    let before = "//! stdout:\n//! wrong\n//! exit: 0\n\nfn main() {\n    return\n}\n";
    let after = blessed(before, "right\n", 3);
    assert_eq!(
        after,
        "//! stdout:\n//! right\n//! exit: 3\n\nfn main() {\n    return\n}\n"
    );
    assert_eq!(
        blessed(&after, "right\n", 3),
        after,
        "a second bless changes nothing"
    );
}

#[test]
fn blessing_keeps_the_other_header_lines() {
    if crate::pool::filtered() {
        return;
    }
    let before = "//! stdout:\n//! wrong\n//! exit: 0\n//! args: a b\n//! wasm: skip threads\n\nfn main() {\n    return\n}\n";
    assert_eq!(
        blessed(before, "right\n", 0),
        "//! stdout:\n//! right\n//! exit: 0\n//! args: a b\n//! wasm: skip threads\n\nfn main() {\n    return\n}\n"
    );
}

#[test]
fn blessing_adds_no_exit_line_for_exit_zero() {
    if crate::pool::filtered() {
        return;
    }
    let before = "//! stdout:\n//! wrong\n\nfn main() {\n    return\n}\n";
    assert_eq!(
        blessed(before, "right\n", 0),
        "//! stdout:\n//! right\n\nfn main() {\n    return\n}\n"
    );
    assert_eq!(
        blessed("fn main() {\n}\n", "x\n", 0),
        "//! stdout:\n//! x\nfn main() {\n}\n"
    );
}
