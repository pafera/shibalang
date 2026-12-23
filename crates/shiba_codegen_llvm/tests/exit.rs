//! A Windows process with LLVM in it skips the detach callbacks, where
//! rpmalloc could wait for ever on a lock that a killed thread held.

#![cfg(all(windows, feature = "llvm", target_env = "msvc"))]

use std::ffi::c_void;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn GetEnvironmentVariableA(name: *const u8, value: *mut u8, size: u32) -> u32;
    fn TerminateProcess(process: *mut c_void, code: u32) -> i32;
}

const CHILD: &str = "SHIBA_EXIT_TEST";

/// What a child ends with when the callbacks did run.
const CALLBACKS_RAN: u32 = 99;

/// Stands for rpmalloc's callback: the last one in the table.
unsafe extern "system" fn last(_module: *mut c_void, reason: u32, _reserved: *mut c_void) {
    let mut value = [0u8; 8];
    // SAFETY: the name ends in NUL, `value` holds the size given, and the
    // pseudo-handle is always valid.
    unsafe {
        if reason == 0
            && GetEnvironmentVariableA(c"SHIBA_EXIT_TEST".as_ptr().cast(), value.as_mut_ptr(), 8)
                != 0
        {
            TerminateProcess(GetCurrentProcess(), CALLBACKS_RAN);
        }
    }
}

#[used]
#[unsafe(link_section = ".CRT$XLY")]
static LAST: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) = last;

#[test]
fn a_process_with_llvm_ends_with_its_code_before_any_detach_callback() {
    if let Ok(code) = std::env::var(CHILD) {
        // Links the backend in, as `init_target` does for a build.
        assert!(shiba_codegen_llvm::version().is_some());
        std::process::exit(code.parse().expect("an exit code"));
    }
    for code in [0, 7, 101] {
        let status = std::process::Command::new(std::env::current_exe().expect("this test"))
            .args([
                "--exact",
                "a_process_with_llvm_ends_with_its_code_before_any_detach_callback",
            ])
            .env(CHILD, code.to_string())
            .status()
            .expect("the child runs");
        assert_eq!(status.code(), Some(code));
    }
}
