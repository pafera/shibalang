//! A program `check` accepts must also build: the backend's `E1009` is for
//! the compiler's own gaps, never for a program the front end let through.
//! Every single-file fixture of `tests/run`, `tests/ui` and
//! `tests/fuzz_found` that checks clean is compiled to an object.

use crate::pool;

use std::fs;
use std::path::{Path, PathBuf};

use shiba_driver::{Emit, Options, PackageSource, Session, StdCache};

fn fixtures() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let mut paths = Vec::new();
    for dir in ["run", "ui", "fuzz_found"] {
        let dir = root.join(dir);
        let entries = fs::read_dir(&dir).unwrap_or_else(|why| panic!("{}: {why}", dir.display()));
        paths.extend(
            entries
                .map(|entry| entry.expect("read the directory").path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "shiba")),
        );
    }
    paths.sort();
    paths
}

/// Compile `text` as a program's `main.shiba`; the rendered errors, if any.
fn compile(text: &str, emit: Emit) -> Option<String> {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).expect("create src");
    fs::write(src.join("main.shiba"), text).expect("write the fixture");
    crate::run::stage_data(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/run")
            .as_path(),
        &src,
    );
    let mut package = PackageSource::load("fixture", dir.path()).expect("load the fixture");
    let std_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std");
    package.add_dependency("std", &std_path).expect("load std");
    let mut session = Session::new(Options {
        root: dir.path().to_path_buf(),
        out_dir: dir.path().join("out"),
        emit,
        ..Options::default()
    });
    session.share_std(StdCache::global());
    let result = session.compile_package(&package);
    (result.is_err() || session.has_errors()).then(|| session.render_diagnostics())
}

pool::shards!(every_program_check_accepts_builds => check_accepts_builds);

fn check_accepts_builds(shard: usize) {
    if crate::pool::filtered() {
        return;
    }
    pool::for_each(&pool::shard(fixtures(), shard), |fixture| {
        let text = fs::read_to_string(fixture).expect("read the fixture");
        // Building checks first, so only a failed build is re-checked.
        let Some(errors) = compile(&text, Emit::Object) else {
            return;
        };
        assert!(
            compile(&text, Emit::Check).is_some(),
            "{}: checks but does not build:\n{errors}",
            fixture.display()
        );
    });
}
