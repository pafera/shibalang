#[path = "fz/compile.rs"]
mod compile;
#[path = "par/fixture_header.rs"]
mod fixture_header;
#[path = "fz/gen.rs"]
mod gen;
#[path = "par/pool.rs"]
mod pool;

#[cfg(unix)] // `scripts/ci.sh` is a Unix shell script
mod affected;
mod artifact_names;
#[cfg(unix)] // builds its C caller with `cc` and loads a `.so`/`.dylib`
mod cdylib;
mod check_implies_build;
mod coverage;
mod fe_fmt_roundtrip;
mod filter_skips;
mod fixture_cache;
mod fuzz_found;
mod fz_differential;
mod fz_mutation;
mod incremental;
mod load_order;
mod run;
mod rust_habits;
#[cfg(unix)] // no sanitizer runtime on Windows (docs/windows.md)
mod sanitize;
mod sc_spec_examples;
mod ui;
mod workflow;

/// A release profile that names Cranelift when `llvm` is off (else E1018).
fn release_spec(spec: Option<shiba_pkg::ProfileSpec>) -> Option<shiba_pkg::ProfileSpec> {
    if cfg!(feature = "llvm") {
        return spec;
    }
    let mut spec = spec.unwrap_or_else(|| shiba_pkg::ProfileSpec {
        name: "release".to_string(),
        opt: None,
        panic: None,
        backend: None,
        lto: None,
        overflow_checks: None,
        target_cpu: None,
        strip: None,
        deps_opt: None,
    });
    spec.backend.get_or_insert_with(|| "cranelift".to_string());
    Some(spec)
}

/// How a program ended, as on Unix: `Ok(code)`, or `Err(signal)` when a
/// signal killed it. Windows has no signals: an abort exits 3 (SIGABRT, 6)
/// and an access violation or stack overflow exits with its NTSTATUS
/// (SIGSEGV, 11), so the fixture headers written for Unix still hold
/// (docs/windows.md). A Windows program that itself exits 3 reads as an abort.
pub(crate) fn ended(status: &std::process::ExitStatus) -> Result<i32, i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.code().ok_or_else(|| status.signal().unwrap_or(0))
    }
    #[cfg(windows)]
    {
        match status.code() {
            Some(3) => Err(6),
            Some(code) if matches!(code as u32, 0xC000_0005 | 0xC000_00FD) => Err(11),
            Some(code) => Ok(code),
            None => Err(0),
        }
    }
}
