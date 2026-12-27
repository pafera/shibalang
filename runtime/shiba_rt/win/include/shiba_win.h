// Shared pieces of the Windows runtime (docs/windows.md): the POSIX
// types UCRT lacks, the clocks, and UTF-8 <-> UTF-16 and error helpers.
//
// The headers in `win/include/` stand in for the POSIX headers the runtime
// includes; they are on the include path only for Windows builds. They must
// not include <windows.h>: it defines names (`near`, `far`, `small`, `ERROR`,
// `min`, `max`) the runtime uses. The `win/*.c` files include it themselves.
#ifndef SHIBA_WIN_H
#define SHIBA_WIN_H

// The runtime uses the plain C names (`getenv`, `strcpy`): no deprecation noise.
#ifndef _CRT_SECURE_NO_WARNINGS
#define _CRT_SECURE_NO_WARNINGS
#endif

#include <stddef.h>
#include <stdint.h>
#include <sys/types.h>

// `off_t` is 32 bits in UCRT; the runtime needs 64-bit file offsets. A macro,
// not a typedef: UCRT may already have typedef'd it (and it is not in every
// configuration).
#ifndef SHIBA_WIN_OFF_T
#define SHIBA_WIN_OFF_T
#define off_t long long
#endif

#ifndef SHIBA_WIN_TYPES
#define SHIBA_WIN_TYPES
typedef intptr_t ssize_t;
typedef int pid_t;
typedef unsigned int uid_t;
typedef unsigned int gid_t;
typedef unsigned int id_t;
typedef unsigned int useconds_t;
typedef unsigned short mode_t;
typedef uint64_t rlim_t;
typedef unsigned int nlink_t;
typedef int64_t blkcnt_t;
typedef int64_t blksize_t;
#endif

// `clock_gettime` clocks; see <time.h> in this directory.
#define CLOCK_REALTIME 0
#define CLOCK_MONOTONIC 1
#define CLOCK_PROCESS_CPUTIME_ID 2
#define CLOCK_THREAD_CPUTIME_ID 3
typedef int clockid_t;

// `utf8` as a NUL-terminated UTF-16 string, from malloc (free it), or NULL
// with errno set (EINVAL for invalid UTF-8, ENOMEM).
wchar_t *shiba_win_wide(const char *utf8);
// `len` bytes of `utf8` (not NUL-terminated) as above.
wchar_t *shiba_win_wide_n(const char *utf8, size_t len);
// A file-system path `utf8` as UTF-16 for a W API, like `shiba_win_wide`, but a
// path of 240+ characters becomes `\\?\` + its full path so it works past
// MAX_PATH. Only for paths: other text must stay as it is.
wchar_t *shiba_win_path(const char *utf8);
// `wide` as a NUL-terminated UTF-8 string, from malloc (free it), or NULL.
char *shiba_win_utf8(const wchar_t *wide);
// The errno value for a Win32 error code (`GetLastError()`), as Rust's
// `std::sys::windows::decode_error_kind` would classify it.
int shiba_win_errno(unsigned long error);
// Set errno from `GetLastError()` and return -1.
int shiba_win_fail(void);
// Commit pages of a `MAP_NORESERVE` region before use (win/fs.c); 1 on success.
int shiba_win_commit(void *addr, size_t len);
// Console control events as `std::signal` (win/sys.c), by signal index (0
// interrupt, 1 terminate; no other has a Windows equivalent). Catch and reset
// return 0 or -errno; next waits up to `timeout_ms` (-1 forever) and returns
// the index, or -1 when none arrived.
int shiba_win_signal_catch(int index);
int shiba_win_signal_reset(int index);
int shiba_win_signal_next(int timeout_ms);
// Processes (win/proc.c), the Windows bodies of rt.c's `shiba_rt_spawn`,
// `shiba_rt_wait` and `shiba_rt_kill`, with their arguments and results.
// `session` starts a new group like `process_group` 0 (a Job Object either way).
int shiba_win_spawn(const char *program, const char *const *args, size_t argc,
                    const char *const *env, size_t envc, int env_clear, const char *cwd,
                    int in_mode, int out_mode, int err_mode, int process_group, int session,
                    uint32_t creation_flags, int32_t *out);
int shiba_win_wait(int pid, int nohang, int32_t *status);
int shiba_win_kill(int pid, int sig);
// Pseudo-terminals (win/proc.c and win/pty.c): a ConPTY console behind one
// descriptor, the read end of its output pipe. `shiba_win_spawn_pty` is the
// Windows body of `shiba_rt_spawn_pty`: `out[0]` is the pid, `out[1]` the
// master descriptor. `shiba_win_pty_write` returns SHIBA_PTY_NOT_MASTER when
// `fd` is no pty master, so `write` can tell an ordinary descriptor from one.
#define SHIBA_PTY_NOT_MASTER (-2)
int shiba_win_spawn_pty(const char *program, const char *const *args, size_t argc,
                        const char *const *env, size_t envc, int env_clear, const char *cwd,
                        int rows, int cols, int32_t *out);
ssize_t shiba_win_pty_write(int fd, const void *buf, size_t len);
int shiba_win_pty_dup(int fd);
int shiba_win_pty_resize(int fd, int rows, int cols);
void shiba_win_pty_forget(int fd);

// ---- internals shared by the win/*.c files and the Windows branches of rt.c ----

// The Win32 HANDLE behind descriptor `fd`, or NULL with errno = EBADF.
void *shiba_win_handle(int fd);
// For `std::os::windows::io`.
void *shiba_win_handle_take(int fd);
void shiba_win_handle_close(void *handle);
int shiba_win_handle_fd(void *handle);
void *shiba_win_child_handle(int pid);
// Rename `from` to `to` (UTF-8) without replacing `to`: 0, or -1 with errno.
int shiba_win_rename_noreplace(const char *from, const char *to);
// The value of environment variable `name` (UTF-8) copied into `out` (`cap`
// bytes, no NUL): its length, or -1 when unset.
long long shiba_win_getenv(const char *name, unsigned char *out, size_t cap);
// Every `NAME=VALUE` entry of the environment, UTF-8, each followed by a NUL,
// in one malloc'd block of `*total` bytes (entries starting with `=` left
// out). NULL with errno on failure.
char *shiba_win_environ(size_t *total);
// The running executable's path (UTF-8) into `out`: its length, or -1 with errno.
int shiba_win_current_exe(char *out, size_t cap);
// The size of the console behind `fd`: 0, or -1 with errno (ENOTTY).
int shiba_win_tty_size(int fd, int *rows, int *cols);
int shiba_win_tty_raw(int fd);
int shiba_win_tty_restore(int fd);
void shiba_win_tty_restore_all(void);
// Stack-overflow reporting: install the handler (main thread), and reserve
// the stack a handler needs (every thread).
void shiba_win_overflow_main(void);
void shiba_win_overflow_thread(void);
// `free` cannot release `_aligned_malloc` memory, so over-aligned blocks are
// remembered: `shiba_win_aligned_live` is how many exist (0: skip the check),
// and `shiba_win_aligned_free` frees `ptr` when it is one (1), else does
// nothing (0).
extern volatile long shiba_win_aligned_live;
int shiba_win_aligned_free(void *ptr);

#endif
