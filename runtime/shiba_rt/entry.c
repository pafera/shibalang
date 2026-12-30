//! The C entry point, in an object of its own.
//!
//! A shared library links the same archive but defines no entry point, so
//! `main` must not share an object with the panic and allocator shims that
//! a library does reference: pulling that object in would leave
//! `_S_shiba_main` undefined.

#include <stdio.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <shellapi.h>
#include <fcntl.h>
#include <io.h>
#include <stdlib.h>
#include "shiba_win.h"
#endif
#ifndef __wasi__
#include <signal.h>
#endif
#if !defined(__wasi__) && !defined(_WIN32)
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdlib.h>
#endif
#ifdef __wasi__
#include <stdlib.h>
#include <unistd.h>
#endif

#ifdef _WIN32
// `shibac test` names a file in SHIBA_PANIC_MARK: an abort creates it (never
// over an existing file), since on Windows exit code 3 alone does not tell an
// abort from `exit(3)`. The variable is dropped so no child inherits it.
static wchar_t abort_mark[MAX_PATH * 2];

static void on_abort(int sig) {
  (void)sig;
  HANDLE file = CreateFileW(abort_mark, GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, NULL,
                            CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
  if (file != INVALID_HANDLE_VALUE) {
    CloseHandle(file);
  }
}

static void watch_abort(void) {
  DWORD n = GetEnvironmentVariableW(L"SHIBA_PANIC_MARK", abort_mark, MAX_PATH * 2);
  if (n > 0 && n < MAX_PATH * 2) {
    SetEnvironmentVariableW(L"SHIBA_PANIC_MARK", NULL);
    signal(SIGABRT, on_abort);
  }
}
#endif

#if !defined(__wasi__) && !defined(_WIN32)
/// Open `/dev/null` on each standard descriptor that is closed, as Rust does: the next file
/// the program opens would get its number, and `println` would write into that file.
static void open_standard_streams(void) {
  int closed[3] = {0, 0, 0};
  int asked = 0;
#ifndef __APPLE__ // Its `poll` does not tell a closed descriptor.
  struct pollfd fds[3] = {{0, 0, 0}, {1, 0, 0}, {2, 0, 0}};
  int ready;
  do {
    ready = poll(fds, 3, 0);
  } while (ready < 0 && errno == EINTR);
  // It fails where fewer than three files may be open.
  asked = ready >= 0;
  for (int fd = 0; asked && fd < 3; fd++) {
    closed[fd] = (fds[fd].revents & POLLNVAL) != 0;
  }
#endif
  for (int fd = 0; !asked && fd < 3; fd++) {
    closed[fd] = fcntl(fd, F_GETFD) < 0 && errno == EBADF;
  }
  for (int fd = 0; fd < 3; fd++) {
    // It gets the lowest number that is free, which is `fd`: the ones below are open now.
    if (closed[fd] && open("/dev/null", O_RDWR) < 0) {
      abort();
    }
  }
}
#endif

extern void _S_shiba_main(void);
extern void shiba_rt_set_args(int argc, char **argv);
extern void shiba_rt_hash_init(void);
extern void shiba_rt_overflow_main(void);
extern void shiba_rt_program_starts(void);
extern void shiba_rt_program_ends(void);

/// Store the arguments, seed the hasher, run the program, flush and exit.
int main(int argc, char **argv) {
#if !defined(__wasi__) && !defined(_WIN32)
  open_standard_streams(); // Before anything else opens a file.
#endif
#ifdef __wasi__
  // wasi-libc starts in `/`; the runner passes the host cwd as PWD.
  const char *pwd = getenv("PWD");
  if (pwd != NULL && pwd[0] == '/') {
    chdir(pwd);
  }
#endif
#ifdef _WIN32
  // Arguments are UTF-8, from the wide command line (`argv` is in the ANSI
  // code page and loses what it cannot hold).
  int wide_argc = 0;
  wchar_t **wide_argv = CommandLineToArgvW(GetCommandLineW(), &wide_argc);
  if (wide_argv != NULL) {
    char **utf8_argv = calloc((size_t)wide_argc + 1, sizeof(char *));
    int ok = utf8_argv != NULL;
    for (int i = 0; ok && i < wide_argc; i++) {
      utf8_argv[i] = shiba_win_utf8(wide_argv[i]);
      ok = utf8_argv[i] != NULL;
    }
    if (ok) {
      argc = wide_argc;
      argv = utf8_argv;
    }
    LocalFree(wide_argv);
  }
  // Binary: a newline must never turn into a carriage return and a newline.
  _setmode(_fileno(stdin), _O_BINARY);
  _setmode(_fileno(stdout), _O_BINARY);
  _setmode(_fileno(stderr), _O_BINARY);
  // `abort()` ends with exit code 3: no message and no crash dialog.
  _set_abort_behavior(0, _WRITE_ABORT_MSG | _CALL_REPORTFAULT);
  watch_abort();
#endif
  shiba_rt_set_args(argc, argv);
  shiba_rt_hash_init();
#if !defined(__wasi__) && !defined(_WIN32)
  // Rust does the same: a write to a closed pipe then returns `EPIPE` instead
  // of ending the program. A spawned child gets the default back.
  signal(SIGPIPE, SIG_IGN);
#endif
#ifndef __wasi__
  // A stack overflow reports itself and aborts.
  shiba_rt_overflow_main();
#endif
  shiba_rt_program_starts();
  _S_shiba_main();
  shiba_rt_program_ends();
  return 0;
}
