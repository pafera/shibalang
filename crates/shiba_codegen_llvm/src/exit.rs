//! A Windows process with LLVM in it ends without its detach callbacks.
//!
//! LLVM's Windows release archive brings rpmalloc, which tidies up in a TLS
//! callback when the process ends. Windows has killed every other thread by
//! then, and one killed inside rpmalloc (codegen still running at a Ctrl-C, or
//! a worker still ending) keeps its spin lock: the last thread then waited for
//! ever, using a whole core, and `TerminateProcess` could not end it.
//!
//! So the first TLS callback ends the process. Everything a program can ask for
//! at its end (`main`'s drops, `atexit`, flushed streams) has run by then, and
//! the kernel frees the rest.

use std::ffi::c_void;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
    fn TerminateProcess(process: *mut c_void, code: u32) -> i32;
}

const DLL_PROCESS_DETACH: u32 = 0;

unsafe extern "system" fn on_detach(_module: *mut c_void, reason: u32, _reserved: *mut c_void) {
    if reason != DLL_PROCESS_DETACH {
        return;
    }
    let mut code = 0;
    // SAFETY: the pseudo-handle is always valid, and `code` outlives the call.
    // `ExitProcess` has stored the exit code before it calls any callback.
    unsafe {
        if GetExitCodeProcess(GetCurrentProcess(), &raw mut code) != 0 {
            TerminateProcess(GetCurrentProcess(), code);
        }
    }
}

// The linker sorts the callbacks by section name: `XLA` is the table's start,
// and rpmalloc's and std's are in `XLB` or later.
#[used]
#[unsafe(link_section = ".CRT$XLAA")]
static ON_DETACH: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) = on_detach;

/// Keep [`ON_DETACH`] in the program: nothing else names it.
pub(crate) fn keep() {
    std::hint::black_box(&raw const ON_DETACH);
}
