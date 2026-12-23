//! A few `tests/run` fixtures that panic, unwind and join threads, built with
//! `--sanitize` (`ASan` + `UBSan`): the run must raise no sanitizer report.
//! Runs in a child process so `SHIBA_SANITIZE` leaks into no other test.

use std::fs;
use std::path::Path;
use std::process::Command;

use shiba_driver::{Emit, Options, PackageSource, Profile, Session, StdCache};

const FIXTURES: &[&str] = &[
    "thread_scope",
    "unwind_containers",
    "unwind_boxed_fnonce",
    // Moves out of `*b`, refills and frees.
    "box_deref_reinit",
    "drop_glue_fields",
    "thread_panic",
    "thread_poison",
    "panic_assert",
    "std_panic_slice",
    "api_panic_shl",
    "thread_scope_reraise",
    "thread_assert_eq_message",
    // The `openat` (`Dir`) and pty paths, which the sanitize gate had
    // not covered.
    "fs_dir_open",
    "fs_dir_at",
    "process_spawn_pty",
    "process_pty_master",
];

#[test]
fn sanitized_fixtures_raise_no_report() {
    if crate::pool::filtered() {
        return;
    }
    if std::env::var_os("SHIBA_SANITIZE").is_none_or(|v| v.is_empty() || v == "0") {
        let out = Command::new(std::env::current_exe().expect("test binary"))
            .args(["sanitize::sanitized_fixtures_raise_no_report", "--exact"])
            .env("SHIBA_SANITIZE", "1")
            .output()
            .expect("run the child");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains("1 passed"), "{text}");
        return;
    }
    for name in FIXTURES {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/run");
        let text = fs::read_to_string(root.join(format!("{name}.shiba"))).expect("read");
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src")).expect("create src");
        fs::write(dir.path().join("src/main.shiba"), &text).expect("write");
        let mut package = PackageSource::load("fixture", dir.path()).expect("load");
        let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
        package.add_dependency("std", &std_path).expect("load std");
        let options = Options {
            root: dir.path().to_path_buf(),
            out_dir: dir.path().join("out"),
            emit: Emit::Exe,
            profile: Profile::Debug,
            ..Options::default()
        };
        let mut session = Session::new(options);
        session.share_std(StdCache::global());
        let artifacts = session
            .compile_package(&package)
            .unwrap_or_else(|why| panic!("{name}: {why}\n{}", session.render_diagnostics()));
        let output = artifacts.output.expect("linked");
        // Leaks have their own gate; a thread that panics under
        // `panic = "abort"` frees nothing (SPEC §5).
        let child = Command::new(output)
            .env("ASAN_OPTIONS", "detect_leaks=0:allocator_may_return_null=1")
            .output()
            .expect("run");
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(
            !stderr.contains("Sanitizer") && !stderr.contains("runtime error"),
            "{name}: {stderr}"
        );
    }
}
