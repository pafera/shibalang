// The pty table: the descriptors of a ConPTY master.
//
// `std::process::Pty` is one descriptor used for reading and writing. ConPTY
// has two pipes, so the descriptor is the read end of the console's output
// pipe (what `read`, `poll` and `PeekNamedPipe` in win/fd.c already handle)
// and this file maps it to the console's input pipe and to the pseudo console
// itself: `write` on such a descriptor goes to the input pipe (win/fd.c calls
// `shiba_win_pty_write` first), `resize` resizes the console, and `close`
// forgets the entry here.
//
// Lifetime rules:
//
// - A `pty_console` is shared by every descriptor that refers to one console
//   (the original and each `shiba_win_pty_dup` copy) and by every thread that
//   uses it: `refs` counts them all, and the record is freed when the last
//   one goes. A thread takes its reference before it uses the record and
//   drops it after, so the waiter never touches freed memory and `forget`
//   never frees a record a thread is still reading.
// - `input` and `console` belong to the record's lock. `write` copies the
//   input handle with `DuplicateHandle` under the lock and writes to the copy
//   after dropping it: a concurrent release cannot close the handle under a
//   write, and a write blocked on a full pipe cannot hold up the release.
//   After the release both are NULL and a write fails with EPIPE.
// - The lock is never held across `ClosePseudoConsole`: on Windows 10 it
//   blocks until the console's output has been read to the end, so `resize`
//   and `close` would block behind it. It runs only on the waiter thread or
//   on a fresh thread, since the reader may be the thread that called
//   `close`.
// - Anonymous pipes are synchronous and `_dup`/`DuplicateHandle` share the
//   file object, so a `PeekNamedPipe` on one descriptor waits while another
//   thread is blocked in `ReadFile` on its copy. That is harmless today:
//   nothing polls a master while another thread reads it.
//
// Declarations: win/include/shiba_win.h (what rt.c and fd.c call) and
// win/pty_internal.h (the record, shared with win/proc.c).

#define _CRT_DECLARE_NONSTDC_NAMES 0
#define _CRT_SECURE_NO_WARNINGS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <io.h>
#include <process.h>

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>

#include "shiba_win.h"
#include "pty_internal.h"

// ---- the ConPTY entry points ---------------------------------------------------------

// Found in kernel32.dll at run time: the runtime links no import library for
// them, so a program still starts on a Windows that has no ConPTY.
static shiba_create_pseudo_console conpty_create;
static shiba_resize_pseudo_console conpty_resize;
static shiba_close_pseudo_console conpty_close;
static INIT_ONCE conpty_once = INIT_ONCE_STATIC_INIT;
static int conpty_code = 0;

static BOOL CALLBACK conpty_resolve(PINIT_ONCE once, PVOID parameter, PVOID *context) {
  (void)once;
  (void)parameter;
  (void)context;
  HMODULE kernel = GetModuleHandleW(L"kernel32.dll");
  if (kernel != NULL) {
    conpty_create = (shiba_create_pseudo_console)(void (*)(void))GetProcAddress(
        kernel, "CreatePseudoConsole");
    conpty_resize = (shiba_resize_pseudo_console)(void (*)(void))GetProcAddress(
        kernel, "ResizePseudoConsole");
    conpty_close = (shiba_close_pseudo_console)(void (*)(void))GetProcAddress(
        kernel, "ClosePseudoConsole");
  }
  conpty_code =
      conpty_create == NULL || conpty_resize == NULL || conpty_close == NULL ? -ENOSYS : 0;
  return TRUE;
}

int shiba_win_pty_api(shiba_create_pseudo_console *create, shiba_resize_pseudo_console *resize,
                      shiba_close_pseudo_console *close) {
  InitOnceExecuteOnce(&conpty_once, conpty_resolve, NULL, NULL);
  if (conpty_code != 0) {
    return conpty_code;
  }
  if (create != NULL) {
    *create = conpty_create;
  }
  if (resize != NULL) {
    *resize = conpty_resize;
  }
  if (close != NULL) {
    *close = conpty_close;
  }
  return 0;
}

// ---- the table -----------------------------------------------------------------------

typedef struct {
  int fd;
  pty_console *pc;
} pty_fd;

static SRWLOCK table_lock = SRWLOCK_INIT;
static pty_fd *entries;
static size_t entry_count;
static size_t entry_cap;
// How many entries there are, readable without the lock: an ordinary write (a
// file, a pipe) stays lock-free while no pty exists.
static volatile LONG entry_live;

// Drop one reference; the record is freed with the last.
static void release_record(pty_console *pc) {
  if (InterlockedDecrement(&pc->refs) == 0) {
    free(pc);
  }
}

// Close the console and the input pipe, if they are still open. Under the
// lock both are swapped out, so a concurrent `write` or `resize` sees them
// gone; the Win32 calls run after the unlock. Only ever called from the
// waiter thread or from a thread of its own (see the file's comment).
static void release_console(pty_console *pc) {
  AcquireSRWLockExclusive(&pc->lock);
  shiba_hpcon console = pc->console;
  HANDLE input = pc->input;
  pc->console = NULL;
  pc->input = NULL;
  ReleaseSRWLockExclusive(&pc->lock);
  if (console != NULL) {
    conpty_close(console);
  }
  if (input != NULL) {
    CloseHandle(input);
  }
}

// A detached thread with a stack of its own. Returns its handle (close it),
// or NULL.
static HANDLE start_thread(unsigned(__stdcall *start)(void *), void *arg) {
  uintptr_t handle = _beginthreadex(NULL, 0, start, arg, 0, NULL);
  return handle == 0 ? NULL : (HANDLE)handle;
}

// The waiter: holds one reference and the child's process handle until the
// child has ended, then closes the console. ConPTY keeps the output pipe open
// after the shell exits until `ClosePseudoConsole`, so without this the
// reader would never see end of file when the user types `exit`.
typedef struct {
  pty_console *pc;
  HANDLE process;
} pty_waiter_arg;

static unsigned __stdcall pty_waiter(void *raw) {
  pty_waiter_arg *arg = raw;
  pty_console *pc = arg->pc;
  HANDLE process = arg->process;
  free(arg);
  WaitForSingleObject(process, INFINITE);
  CloseHandle(process);
  // A moment for ConPTY to flush its last frame before the pipe ends, so a
  // short-lived command's output is not cut off.
  Sleep(100);
  release_console(pc);
  release_record(pc);
  return 0;
}

// The thread `forget` starts when the last descriptor goes while the console
// is still open: `ClosePseudoConsole` ends the attached clients, as SIGHUP
// does on Unix. It runs on a thread of its own because `close` may be called
// by the reader, and the close blocks until the output has been read.
static unsigned __stdcall pty_closer(void *raw) {
  pty_console *pc = raw;
  release_console(pc);
  release_record(pc);
  return 0;
}

// Call with `table_lock` held: the index of `fd`'s entry, or -1.
static size_t find_entry(int fd) {
  for (size_t i = 0; i < entry_count; i++) {
    if (entries[i].fd == fd) {
      return i;
    }
  }
  return (size_t)-1;
}

// Call with `table_lock` held exclusively: add `fd`'s entry. 0, or -ENOMEM.
static int table_add(int fd, pty_console *pc) {
  if (entry_count == entry_cap) {
    size_t bigger = entry_cap == 0 ? 16 : entry_cap * 2;
    pty_fd *grown = realloc(entries, bigger * sizeof *grown);
    if (grown == NULL) {
      return -ENOMEM;
    }
    entries = grown;
    entry_cap = bigger;
  }
  entries[entry_count++] = (pty_fd){fd, pc};
  InterlockedExchange(&entry_live, (LONG)entry_count);
  return 0;
}

// The record of the pty master `fd` with a reference taken for the caller
// (release it with `release_record`), or NULL when `fd` is no pty master.
static pty_console *borrow_record(int fd) {
  if (InterlockedOr(&entry_live, 0) == 0) {
    return NULL;
  }
  AcquireSRWLockShared(&table_lock);
  size_t at = find_entry(fd);
  pty_console *pc = at == (size_t)-1 ? NULL : entries[at].pc;
  if (pc != NULL) {
    InterlockedIncrement(&pc->refs);
  }
  ReleaseSRWLockShared(&table_lock);
  return pc;
}

int shiba_win_pty_register(int fd, HANDLE input, shiba_hpcon console, HANDLE process) {
  pty_console *pc = calloc(1, sizeof *pc);
  if (pc == NULL) {
    return -ENOMEM;
  }
  pty_waiter_arg *arg = malloc(sizeof *arg);
  if (arg == NULL) {
    free(pc);
    return -ENOMEM;
  }
  pc->refs = 2; // the descriptor and the waiter
  pc->fds = 1;
  pc->input = input;
  pc->console = console;
  // (SRWLOCK_INIT is all zeros, which calloc has already done.)
  AcquireSRWLockExclusive(&table_lock);
  int code = table_add(fd, pc);
  ReleaseSRWLockExclusive(&table_lock);
  if (code != 0) {
    free(arg);
    free(pc);
    return code;
  }
  arg->pc = pc;
  arg->process = process;
  HANDLE thread = start_thread(pty_waiter, arg);
  if (thread == NULL) {
    // Undo: the entry is brand new and only this thread knows the descriptor,
    // so nothing else can have borrowed it.
    AcquireSRWLockExclusive(&table_lock);
    size_t at = find_entry(fd);
    if (at != (size_t)-1) {
      entries[at] = entries[--entry_count];
      InterlockedExchange(&entry_live, (LONG)entry_count);
    }
    ReleaseSRWLockExclusive(&table_lock);
    free(arg);
    free(pc);
    return -ENOMEM;
  }
  CloseHandle(thread);
  return 0;
}

// `write` on a pty master (win/fd.c): the bytes go to the console's input
// pipe. Returns the count, or -1 with errno (EPIPE once the console is
// closed); SHIBA_PTY_NOT_MASTER when `fd` is no pty master at all.
ssize_t shiba_win_pty_write(int fd, const void *buf, size_t len) {
  pty_console *pc = borrow_record(fd);
  if (pc == NULL) {
    return SHIBA_PTY_NOT_MASTER;
  }
  if (len == 0) {
    release_record(pc);
    return 0;
  }
  HANDLE copy = NULL;
  int failed = 0;
  AcquireSRWLockShared(&pc->lock);
  if (pc->input == NULL) {
    failed = EPIPE;
  } else if (!DuplicateHandle(GetCurrentProcess(), pc->input, GetCurrentProcess(), &copy, 0,
                              FALSE, DUPLICATE_SAME_ACCESS)) {
    failed = shiba_win_errno(GetLastError());
  }
  ReleaseSRWLockShared(&pc->lock);
  release_record(pc);
  if (failed != 0) {
    errno = failed;
    return -1;
  }
  if (len > (size_t)1 << 30) {
    len = (size_t)1 << 30;
  }
  DWORD put = 0;
  BOOL ok = WriteFile(copy, buf, (DWORD)len, &put, NULL);
  DWORD error = ok ? 0 : GetLastError();
  CloseHandle(copy);
  if (!ok) {
    errno = shiba_win_errno(error);
    return -1;
  }
  return (ssize_t)put;
}

// A second descriptor on the same console (`Pty::try_clone`): a duplicate of
// the output pipe, never inherited (`_dup` would make it inheritable, and
// Unix's `pty_dup` is close-on-exec). Returns the descriptor, or -errno.
int shiba_win_pty_dup(int fd) {
  pty_console *pc = borrow_record(fd);
  if (pc == NULL) {
    return -EBADF;
  }
  HANDLE source = shiba_win_handle(fd);
  HANDLE copy = NULL;
  if (source == NULL || !DuplicateHandle(GetCurrentProcess(), source, GetCurrentProcess(), &copy,
                                         0, FALSE, DUPLICATE_SAME_ACCESS)) {
    release_record(pc);
    return -EBADF;
  }
  int dup_fd = _open_osfhandle((intptr_t)copy, _O_BINARY | _O_NOINHERIT);
  if (dup_fd < 0) {
    CloseHandle(copy);
    release_record(pc);
    return -EMFILE;
  }
  // The reference `borrow_record` took is the new entry's.
  AcquireSRWLockExclusive(&table_lock);
  int code = table_add(dup_fd, pc);
  if (code == 0) {
    pc->fds++;
  }
  ReleaseSRWLockExclusive(&table_lock);
  if (code != 0) {
    _close(dup_fd);
    release_record(pc);
    return code;
  }
  return dup_fd;
}

// `ResizePseudoConsole` under the record's lock: 0, -ENOTTY when `fd` is no
// pty master, -EBADF when its console is closed, -EINVAL for a size a `COORD`
// cannot hold, or -EIO when Windows refused the resize.
int shiba_win_pty_resize(int fd, int rows, int cols) {
  pty_console *pc = borrow_record(fd);
  if (pc == NULL) {
    return -ENOTTY;
  }
  if (rows <= 0 || rows > 32767 || cols <= 0 || cols > 32767) {
    release_record(pc);
    return -EINVAL;
  }
  COORD size = {(SHORT)cols, (SHORT)rows};
  int code = 0;
  AcquireSRWLockShared(&pc->lock);
  if (pc->console == NULL) {
    code = -EBADF;
  } else if (FAILED(conpty_resize(pc->console, size))) {
    code = -EIO;
  }
  ReleaseSRWLockShared(&pc->lock);
  release_record(pc);
  return code;
}

// `close(fd)` on a pty master (win/fd.c): the entry goes. With the last
// descriptor the console is closed too, which ends the attached clients, as
// SIGHUP does on Unix; otherwise a closed terminal would leave the shell and
// its conhost running forever.
void shiba_win_pty_forget(int fd) {
  if (InterlockedOr(&entry_live, 0) == 0) {
    return;
  }
  AcquireSRWLockExclusive(&table_lock);
  size_t at = find_entry(fd);
  if (at == (size_t)-1) {
    ReleaseSRWLockExclusive(&table_lock);
    return;
  }
  pty_console *pc = entries[at].pc;
  entries[at] = entries[--entry_count];
  InterlockedExchange(&entry_live, (LONG)entry_count);
  // One reference of our own, so the record cannot be freed under us while
  // the descriptor's goes.
  InterlockedIncrement(&pc->refs);
  LONG fds_left = --pc->fds;
  ReleaseSRWLockExclusive(&table_lock);
  if (fds_left > 0) {
    // Another descriptor still refers to the console: it stays open.
    release_record(pc); // ours
    release_record(pc); // the descriptor's
    return;
  }
  // The last descriptor: close the console, which ends the attached clients
  // (as SIGHUP does on Unix), on a thread of its own, since the caller may
  // be the reader. That thread drops the reference we hold; the waiter still
  // holds its own until the child ends.
  release_record(pc); // the descriptor's
  HANDLE thread = start_thread(pty_closer, pc);
  if (thread != NULL) {
    CloseHandle(thread);
  } else {
    // No thread to be had: the waiter still closes the console when the
    // child ends.
    release_record(pc);
  }
}
