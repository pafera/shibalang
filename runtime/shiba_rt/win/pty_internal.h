// The pseudo-terminal record shared by win/proc.c, win/pty.c and win/fd.c.
// Private to the Windows runtime: it includes <windows.h>, which
// win/include/shiba_win.h must not.
#ifndef SHIBA_WIN_PTY_INTERNAL_H
#define SHIBA_WIN_PTY_INTERNAL_H

#include <windows.h>

// The SDK spells a pseudo console `HPCON`, but the runtime builds without
// `_WIN32_WINNT` and an older SDK has neither the type nor
// `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`. The ABI is a `VOID *`, so the
// runtime names its own.
typedef VOID *shiba_hpcon;

#ifndef PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE
#define PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE 0x00020016
#endif

// The ConPTY entry points, found in kernel32.dll at run time (no import
// library: a program still starts on a Windows that has none).
typedef HRESULT(WINAPI *shiba_create_pseudo_console)(COORD, HANDLE, HANDLE, DWORD,
                                                     shiba_hpcon *);
typedef HRESULT(WINAPI *shiba_resize_pseudo_console)(shiba_hpcon, COORD);
typedef VOID(WINAPI *shiba_close_pseudo_console)(shiba_hpcon);

// The three entry points, resolved once. NULL for one the caller does not
// need. 0, or -ENOSYS when this Windows has no ConPTY (before 10 1809).
int shiba_win_pty_api(shiba_create_pseudo_console *create,
                      shiba_resize_pseudo_console *resize,
                      shiba_close_pseudo_console *close);

// One pseudo console, shared by every descriptor that refers to it (win/pty.c).
typedef struct pty_console {
  LONG refs;           // descriptors plus the threads that use it
  LONG fds;            // how many descriptors refer to it (guarded by the table lock)
  HANDLE input;        // write end of the input pipe (keyboard -> console)
  shiba_hpcon console; // NULL once closed
  SRWLOCK lock;
} pty_console;

// `fd` is the descriptor of the console's output pipe, `input` the write end
// of its input pipe, and `process` a duplicate of the child's handle. Takes
// one reference for the descriptor and one for the waiter thread, which owns
// `process` from here on and closes the console once the child has ended.
// 0, or -errno: on failure the caller still owns `input`, `console` and
// `process`.
int shiba_win_pty_register(int fd, HANDLE input, shiba_hpcon console, HANDLE process);

#endif
