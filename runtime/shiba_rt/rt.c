// The shibalang runtime: program start, arguments, panics, output and memory.
// Everything here may be called from any thread.
//
// Every shibalang program links this archive. `main` lives here rather than in
// generated code because the program's arguments must be stored before the
// shibalang entry point runs, and because a C compiler owns the process ABI.
//
// Licence: GPL-3.0-or-later with the exception in RUNTIME-EXCEPTION.md.

// `renameat2`, `copy_file_range` and the GNU `strerror_r` need it on Linux.
#if defined(__linux__) && !defined(_GNU_SOURCE)
#define _GNU_SOURCE
#endif

#ifdef __APPLE__
#include <malloc/malloc.h>
#endif
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <math.h>
#include <pthread.h>
#ifndef __wasi__
#include <spawn.h>
#endif
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/stat.h>
#include <poll.h>
#ifndef __wasi__
// wasi-libc's signal.h is an `#error` unless the emulation is asked for, and
// nothing here needs signals there: every call that would panics instead.
#include <signal.h>
#endif
#ifndef __wasi__
#include <grp.h>
#include <pwd.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/statvfs.h>
#include <sys/wait.h>
#include <termios.h>
#endif
#ifdef __APPLE__
#include <mach-o/dyld.h>
#include <copyfile.h>
#include <libproc.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <sys/clonefile.h>
#endif
#ifdef __linux__
#include <sys/syscall.h>
#ifndef RENAME_NOREPLACE
#define RENAME_NOREPLACE 1
#endif
#endif
#include <time.h>
#include <unistd.h>

// A call that may block outside the virtual clock (thread.c); one
// relaxed load unpaused.
extern int shiba_rt_vc_mode;
uint64_t shiba_rt_io_begin(void);
void shiba_rt_io_end(uint64_t token);
void shiba_rt_vc_child(int32_t pid);
#define SHIBA_BLOCKING(stmt)                                                   \
  do {                                                                         \
    uint64_t io_ = __atomic_load_n(&shiba_rt_vc_mode, __ATOMIC_RELAXED) == 1   \
                       ? shiba_rt_io_begin()                                   \
                       : 0;                                                    \
    stmt;                                                                      \
    shiba_rt_io_end(io_);                                                      \
  } while (0)
#if !defined(__APPLE__) && !defined(__wasi__)
#include <sys/random.h>
#endif
#ifdef __GLIBC__
#include <malloc.h>
#endif

// UCRT's `environ` is a macro for a call; the Windows environment is read by
// `shiba_win_environ` and `shiba_win_getenv` (win/sys.c).
#ifndef _WIN32
extern char **environ;
#endif

// One process-wide lock around every `environ` access (the runtime's
// own spawn included), so a reader never sees a string `setenv`/`unsetenv`
// is replacing. Readers get copies.
static pthread_rwlock_t shiba_env_lock = PTHREAD_RWLOCK_INITIALIZER;

// Descriptors made in two steps (create, then FD_CLOEXEC) where the OS
// has no atomic form (macOS pipe/socket/kqueue) hold this lock across both;
// `fork` holds it too, so a forked child never inherits one half-made.
// `accept` on macOS can't join: it blocks, and holding the lock would stall
// every spawn, so its window stays open (documented in std::net).
static pthread_mutex_t shiba_fd_mutex = PTHREAD_MUTEX_INITIALIZER;
void shiba_rt_fd_lock(void) { pthread_mutex_lock(&shiba_fd_mutex); }
void shiba_rt_fd_unlock(void) { pthread_mutex_unlock(&shiba_fd_mutex); }

/// The entry point the compiler emits for the program's `main`.
extern void _S_shiba_main(void);

static int shiba_argc = 0;
static char **shiba_argv = NULL;

/// The number of arguments the program was started with.
size_t shiba_rt_argc(void) { return (size_t)shiba_argc; }

/// Argument `idx`, or NULL when there is none, with its length in `len`.
const char *shiba_rt_args(size_t idx, size_t *len) {
  if (len != NULL) {
    *len = 0;
  }
  if (idx >= (size_t)shiba_argc || shiba_argv == NULL) {
    return NULL;
  }
  const char *arg = shiba_argv[idx];
  if (arg == NULL) {
    return NULL;
  }
  if (len != NULL) {
    *len = strlen(arg);
  }
  return arg;
}

/// Write `bytes` to `buffer` as a JSON string body, escaping what must be.
static void shiba_json_escape(FILE *buffer, const char *bytes, size_t len) {
  for (size_t i = 0; i < len; i++) {
    unsigned char byte = (unsigned char)bytes[i];
    switch (byte) {
    case '"':
      fputs("\\\"", buffer);
      break;
    case '\\':
      fputs("\\\\", buffer);
      break;
    case '\n':
      fputs("\\n", buffer);
      break;
    case '\r':
      fputs("\\r", buffer);
      break;
    case '\t':
      fputs("\\t", buffer);
      break;
    default:
      if (byte < 0x20) {
        fprintf(buffer, "\\u%04x", byte);
      } else {
        fputc(byte, buffer);
      }
    }
  }
}

/// The text a panic code stands for, used when the raiser gave no message.
static const char *shiba_default_message(const char *code, size_t code_len) {
  if (code == NULL || code_len != 5) {
    return "";
  }
  if (memcmp(code, "P0001", 5) == 0) {
    return "index out of bounds";
  }
  if (memcmp(code, "P0002", 5) == 0) {
    return "integer overflow";
  }
  if (memcmp(code, "P0003", 5) == 0) {
    return "RefCell borrow conflict";
  }
  if (memcmp(code, "P0004", 5) == 0) {
    return "division or remainder by zero";
  }
  if (memcmp(code, "P0005", 5) == 0) {
    return "assertion failed";
  }
  if (memcmp(code, "P0006", 5) == 0) {
    return "string index is not on a character boundary";
  }
  if (memcmp(code, "P0007", 5) == 0) {
    return "explicit panic";
  }
  return "";
}

void shiba_rt_thread_record(const char *code, size_t code_len,
                            const char *message, size_t message_len);
void shiba_rt_thread_unwind(void);
int shiba_rt_thread_catches(void);
void shiba_rt_thread_cancelling(int on);

/// Runs the cleanup records of this thread's live frames (thread.c). Returns 0
/// when a drop that was already running panicked.
int shiba_rt_cleanup_run(void);
void shiba_rt_locks_release(void);

_Noreturn void shiba_rt_exit(int code);

/// Put every raw terminal back: the panic and exit paths call it, so a
/// program that dies does not leave the user's terminal in raw mode. `drain`:
/// first wait until what was written to it is read, which may never happen.
void shiba_rt_tty_restore_all(int drain);

/// End the process at once: `abort()`, or on WASI (no signals) flush and exit
/// 134, the status a native abort gives.
static _Noreturn void shiba_rt_die(void) {
#ifdef __wasi__
  fflush(NULL);
  _Exit(134);
#else
  shiba_rt_tty_restore_all(0);
  abort();
#endif
}

/// Whether this thread runs the program's `main`. A library's caller is no
/// program of ours to end with an exit code: a panic there aborts.
static __thread int program_main = 0;
/// Whether `shibac test` started this process for one test. A panic then
/// aborts, to tell it from a test that calls `exit(101)`.
static int test_process = 0;
/// Whether this thread has called `exit`, which must not be done twice.
static __thread int exiting = 0;

/// Called by `main` before the program's.
void shiba_rt_program_starts(void) { program_main = 1; }

/// Called by `main` after the program's, and before each `exit`: a handler that
/// panics now aborts.
void shiba_rt_program_ends(void) {
#ifdef __linux__
  // glibc's `exit` is not for two threads at once before 2.41: the second one
  // waits for the end, as in Rust.
  static int taken = 0;
  if (!exiting && __atomic_exchange_n(&taken, 1, __ATOMIC_ACQ_REL)) {
    for (;;) {
      pause();
    }
  }
#endif
  exiting = 1;
}

/// The program's panic unit defines it as 1 if the profile asks for `panic =
/// "abort"`, which without that is only the default.
__attribute__((weak)) const uint64_t shiba_rt_panic_aborts = 0;

/// End the process after a panic that nothing catches, once its frames'
/// values are dropped: with exit code 101 if it left `main`, as in Rust, else
/// at once. Rust's wasm32-wasip1 programs always abort.
_Noreturn void shiba_rt_panic_ends(void) {
#ifndef __wasi__
  int aborts = *(const volatile uint64_t *)&shiba_rt_panic_aborts != 0;
  // `exit` runs handlers, which may panic.
  if (program_main && !test_process && !aborts && !exiting) {
    shiba_rt_locks_release();
    // Not as `exit`, which waits until what was written is read.
    shiba_rt_tty_restore_all(0);
    shiba_rt_exit(101);
  }
#endif
  shiba_rt_die();
}

/// `std::panic::set_hook`'s trampoline, or NULL for the JSON record.
typedef void (*shiba_panic_hook)(const char *code, size_t code_len,
                                 const char *message, size_t message_len,
                                 const char *file, size_t file_len,
                                 uint32_t line, uint32_t col);
static shiba_panic_hook panic_hook = NULL;
static __thread int in_hook = 0;

/// Install `hook` (NULL: the default record).
void shiba_rt_set_panic_hook(shiba_panic_hook hook) {
  __atomic_store_n(&panic_hook, hook, __ATOMIC_SEQ_CST);
}

/// Back to the default record.
void shiba_rt_clear_panic_hook(void) {
  __atomic_store_n(&panic_hook, NULL, __ATOMIC_SEQ_CST);
}

/// Print the default panic record: one JSON object on stderr.
void shiba_rt_panic_record(const char *code, size_t code_len,
                           const char *message, size_t message_len,
                           const char *file, size_t file_len, uint32_t line,
                           uint32_t col) {
  flockfile(stderr);
  fputs("{\"panic\":{\"code\":\"", stderr);
  shiba_json_escape(stderr, code == NULL ? "" : code, code_len);
  fputs("\",\"message\":\"", stderr);
  shiba_json_escape(stderr, message, message_len);
  fputs("\",\"file\":\"", stderr);
  shiba_json_escape(stderr, file == NULL ? "" : file, file_len);
  fprintf(stderr, "\",\"line\":%u,\"col\":%u}}\n", (unsigned)line,
          (unsigned)col);
  fflush(stderr);
  funlockfile(stderr);
}

/// Print a panic as one JSON object and end the program, or in a spawned
/// thread the thread. `col` is 0 when unknown; `code` is `code_len` bytes.
_Noreturn void shiba_rt_panic_coded(const char *code, size_t code_len,
                                    const char *message, size_t message_len,
                                    const char *file, size_t file_len,
                                    uint32_t line, uint32_t col) {
  if (code == NULL) {
    code_len = 0;
  }
  if (message == NULL || message_len == 0) {
    message = shiba_default_message(code, code_len);
    message_len = strlen(message);
  }
  shiba_panic_hook hook = __atomic_load_n(&panic_hook, __ATOMIC_SEQ_CST);
  // A panic inside the hook prints the record and aborts.
  if (hook != NULL && in_hook) {
    hook = NULL;
    in_hook = 2;
  }
  if (hook != NULL) {
    in_hook = 1;
    hook(code == NULL ? "" : code, code_len, message, message_len,
         file == NULL ? "" : file, file_len, line, col);
    in_hook = 0;
  } else {
    shiba_rt_panic_record(code, code_len, message, message_len, file,
                          file_len, line, col);
  }
  if (in_hook == 2) {
    shiba_rt_die();
  }
  // Copy the text first: the frames about to unwind may own it.
  shiba_rt_thread_record(code, code_len, message, message_len);
  // Drop what the frames still hold, then end the thread or program. A panic
  // from inside one of those drops aborts: unwinding twice is not possible.
  if (!shiba_rt_cleanup_run()) {
    shiba_rt_die();
  }
  // In a spawned thread this does not return: `join` reports the panic.
  shiba_rt_thread_unwind();
  shiba_rt_panic_ends();
}

/// Raise a panic nothing prints and no hook sees, when a `catch` or a spawned
/// thread's `join` will report it; return when neither would. With `cancel`
/// it stops a call and is no panic: locks are not poisoned.
void shiba_rt_panic_quiet(const char *code, size_t code_len,
                          const char *message, size_t message_len,
                          int32_t cancel) {
  if (!shiba_rt_thread_catches()) {
    return;
  }
  shiba_rt_thread_record(code, code_len, message, message_len);
  shiba_rt_thread_cancelling(cancel);
  if (!shiba_rt_cleanup_run()) {
    shiba_rt_die();
  }
  shiba_rt_thread_unwind();
  shiba_rt_panic_ends();
}

/// `shiba_rt_panic_coded` with a NUL-terminated `code`.
_Noreturn void shiba_rt_panic_at(const char *code, const char *message,
                                 size_t message_len, const char *file,
                                 size_t file_len, uint32_t line,
                                 uint32_t col) {
  shiba_rt_panic_coded(code, code == NULL ? 0 : strlen(code), message,
                       message_len, file, file_len, line, col);
}

/// A failed built-in index check: the message names both numbers.
_Noreturn void shiba_rt_panic_index(size_t index, size_t len, const char *file,
                                    size_t file_len, uint32_t line,
                                    uint32_t col) {
  char text[96];
  int n = snprintf(text, sizeof text, "index %zu out of range for length %zu",
                   index, len);
  shiba_rt_panic_coded("P0001", 5, text, (size_t)n, file, file_len, line, col);
}

/// Print a panic as one JSON object and abort.
_Noreturn void shiba_rt_panic(const char *code, const char *message,
                              size_t message_len, const char *file,
                              size_t file_len, uint32_t line) {
  shiba_rt_panic_at(code, message, message_len, file, file_len, line, 0);
}

/// Write `len` bytes from `ptr` to the file descriptor `fd`, retrying partial
/// writes and EINTR. Returns the bytes written, or `-errno` when none could be.
intptr_t shiba_rt_write(int fd, const char *ptr, size_t len) {
  size_t written = 0;
  while (written < len) {
    ssize_t step = write(fd, ptr + written, len - written);
    if (step < 0 && errno == EINTR) {
      continue;
    }
    if (step < 0) {
      return written == 0 ? (intptr_t)-errno : (intptr_t)written;
    }
    if (step == 0) {
      return written == 0 ? (intptr_t)-EIO : (intptr_t)written;
    }
    written += (size_t)step;
  }
  return (intptr_t)written;
}

/// Read up to `len` bytes from the file descriptor `fd` into `ptr`, retrying
/// EINTR. Returns the count, or `-errno`.
intptr_t shiba_rt_read(int fd, char *ptr, size_t len) {
  for (;;) {
    ssize_t count;
    SHIBA_BLOCKING(count = read(fd, ptr, len));
    if (count >= 0) {
      return (intptr_t)count;
    }
    if (errno != EINTR) {
      return -(intptr_t)errno;
    }
  }
}

/// Why `shiba_rt_c_path` last returned NULL: `EINVAL` or `ENOMEM`.
static __thread int shiba_rt_path_error = ENOMEM;

/// `path` as a NUL-terminated copy in `stack` (`PATH_MAX` bytes) when it
/// fits, else on the heap; NULL when the path holds a NUL (`EINVAL`) or the
/// allocator cannot (`ENOMEM`).
static char *shiba_rt_c_path(char *stack, const char *path, size_t len) {
  if (memchr(path, 0, len) != NULL) {
    shiba_rt_path_error = EINVAL;
    return NULL;
  }
  shiba_rt_path_error = ENOMEM;
  char *name = len < PATH_MAX ? stack : malloc(len + 1);
  if (name == NULL) {
    return NULL;
  }
  memcpy(name, path, len);
  name[len] = 0;
  return name;
}

/// Declare `name`, the C copy of a path, with its stack buffer.
#define SHIBA_PATH(name, path, len)                                            \
  char name##_stack[PATH_MAX];                                                 \
  char *name = shiba_rt_c_path(name##_stack, path, len)

/// Release what `SHIBA_PATH` declared.
#define SHIBA_PATH_FREE(name)                                                  \
  do {                                                                         \
    if (name != name##_stack) {                                                \
      free(name);                                                              \
    }                                                                          \
  } while (0)

/// Clone `from` to `to` sharing storage (copy-on-write): macOS `clonefile`
/// with `CLONE_NOFOLLOW`, so a symbolic link is cloned as the link itself.
/// Returns 0, or `-errno` (`-ENOTSUP` where the platform cannot clone at all;
/// `-EXDEV` on another volume).
int shiba_rt_clonefile(const char *from, size_t from_len, const char *to,
                       size_t to_len) {
#if defined(__APPLE__)
  SHIBA_PATH(a, from, from_len);
  SHIBA_PATH(b, to, to_len);
  if (a == NULL || b == NULL) {
    SHIBA_PATH_FREE(a);
    SHIBA_PATH_FREE(b);
    return -shiba_rt_path_error;
  }
  int code;
  do {
    code = clonefile(a, b, CLONE_NOFOLLOW);
  } while (code != 0 && errno == EINTR);
  int saved = code != 0 ? errno : 0;
  SHIBA_PATH_FREE(a);
  SHIBA_PATH_FREE(b);
  return code != 0 ? -saved : 0;
#else
  // No copy-on-write clone: the caller falls back (no byte copy).
  (void)from;
  (void)from_len;
  (void)to;
  (void)to_len;
  return -ENOTSUP;
#endif
}

/// Open the `len`-byte path `path`. `flags` is a bit set: 1 read, 2 write,
/// 4 create, 8 truncate, 16 append, 32 create-new, 64 no-follow. Returns the
/// descriptor, or `-errno`.
int shiba_rt_open(const char *path, size_t len, int flags, int mode, int extra) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  // `append` alone writes, as Rust's `OpenOptions` does.
  int writing = (flags & 2) != 0 || (flags & 16) != 0;
  int how = O_CLOEXEC;
  if ((flags & 1) != 0 && writing) {
    how |= O_RDWR;
  } else if (writing) {
    how |= O_WRONLY;
  } else {
    how |= O_RDONLY;
  }
  if ((flags & 4) != 0) {
    how |= O_CREAT;
  }
  if ((flags & 8) != 0) {
    how |= O_TRUNC;
  }
  if ((flags & 16) != 0) {
    how |= O_APPEND;
  }
  if ((flags & 32) != 0) {
    // `O_EXCL` only means anything together with `O_CREAT`.
    how |= O_CREAT | O_EXCL;
  }
  if ((flags & 64) != 0) {
#if defined(O_NOFOLLOW)
    how |= O_NOFOLLOW;
#elif defined(SHIBA_O_NOFOLLOW)
    how |= SHIBA_O_NOFOLLOW;
#endif
  }
  if ((flags & 128) != 0) {
    how |= O_NONBLOCK;
  }
  // Raw `open` flags from `custom_flags` (always close-on-exec).
#ifdef SHIBA_O_NOFOLLOW
  // Rust code means `FILE_FLAG_NO_BUFFERING` by this bit.
  extra &= ~SHIBA_O_NOFOLLOW;
#endif
  how |= extra;
  int fd;
  do {
    fd = open(name, how, mode);
  } while (fd < 0 && errno == EINTR);
  SHIBA_PATH_FREE(name);
  return fd < 0 ? -errno : fd;
}

/// Read up to `len` bytes from `fd` at `offset`, leaving the position alone.
/// Returns the bytes read, or `-errno`.
intptr_t shiba_rt_pread(int fd, char *ptr, size_t len, int64_t offset) {
  for (;;) {
    ssize_t count = pread(fd, ptr, len, (off_t)offset);
    if (count < 0 && errno == EINTR) {
      continue;
    }
    return count < 0 ? (intptr_t)-errno : (intptr_t)count;
  }
}

/// Write up to `len` bytes to `fd` at `offset`, leaving the position alone.
/// Returns the bytes written, or `-errno`.
intptr_t shiba_rt_pwrite(int fd, const char *ptr, size_t len, int64_t offset) {
  for (;;) {
    ssize_t count = pwrite(fd, ptr, len, (off_t)offset);
    if (count < 0 && errno == EINTR) {
      continue;
    }
    return count < 0 ? (intptr_t)-errno : (intptr_t)count;
  }
}

/// Map `len` bytes of `fd` read-only, shared with every other mapper.
/// Returns the address, or `-errno`.
intptr_t shiba_rt_mmap(int fd, size_t len) {
#ifdef __wasi__
  // wasi has no `mmap`; a program there reads the file instead.
  (void)fd;
  (void)len;
  return (intptr_t)-ENOSYS;
#else
  if (len == 0) {
    return (intptr_t)-EINVAL;
  }
  void *at = mmap(NULL, len, PROT_READ, MAP_PRIVATE, fd, 0);
  if (at == MAP_FAILED) {
    return (intptr_t)-errno;
  }
  return (intptr_t)at;
#endif
}

/// Release what `shiba_rt_mmap` mapped.
void shiba_rt_munmap(intptr_t address, size_t len) {
#ifdef __wasi__
  (void)address;
  (void)len;
#else
  if (address != 0 && len != 0) {
    munmap((void *)address, len);
  }
#endif
}

/// Move `fd`'s position: `whence` 0 from the start, 1 from the current
/// position, 2 from the end. Returns the new position, or `-errno`.
int64_t shiba_rt_lseek(int fd, int64_t offset, int whence) {
  off_t at = lseek(fd, (off_t)offset, whence);
  return at < 0 ? (int64_t)-errno : (int64_t)at;
}

/// Cut `fd` down to `len` bytes, or grow it. Returns 0, or `-errno`.
int shiba_rt_ftruncate(int fd, int64_t len) {
  return ftruncate(fd, (off_t)len) == 0 ? 0 : -errno;
}

/// This thread's `shiba_rt_fsync` calls, for tests.
static __thread uint64_t fsync_calls = 0;

uint64_t shiba_rt_fsync_calls(void) { return fsync_calls; }

/// Push `fd`'s contents to the device. `data_only` skips the metadata, and on
/// macOS asks for `F_FULLFSYNC` when it is 0. Returns 0, or `-errno`.
int shiba_rt_fsync(int fd, int data_only) {
  fsync_calls++;
#if defined(__APPLE__)
  if (!data_only) {
    if (fcntl(fd, F_FULLFSYNC) == 0) {
      return 0;
    }
    if (errno != EINVAL && errno != ENOTSUP) {
      return -errno;
    }
  }
  return fsync(fd) == 0 ? 0 : -errno;
#else
  int rc = data_only ? fdatasync(fd) : fsync(fd);
  return rc == 0 ? 0 : -errno;
#endif
}

/// The portable kind of the error `code` (a negative errno): the index
/// `std::io::Error`'s table maps to an `ErrorKind` (0 not found, 1 permission
/// denied, 2 already exists, 3 anything else, then the kinds appended later).
int shiba_rt_error_kind(int code) {
  switch (-code) {
  case ENOENT:
    return 0;
  case EACCES:
  case EPERM:
    return 1;
  case EEXIST:
    return 2;
  case EPIPE:
    return 10;
#if EAGAIN != EWOULDBLOCK
  case EWOULDBLOCK:
#endif
  case EAGAIN:
    return 11;
  case EINVAL:
    return 12;
  case ETIMEDOUT:
    return 13;
  case EINTR:
    return 14;
  case ENOTDIR:
    return 15;
  case EISDIR:
    return 16;
  case ENOTEMPTY:
    return 17;
  case EROFS:
    return 18;
  case ENOSPC:
    return 19;
  case EFBIG:
    return 20;
  case EXDEV:
    return 21;
  case ENAMETOOLONG:
    return 22;
#ifdef ENOTSUP
  case ENOTSUP:
    return 23;
#endif
#if defined(EOPNOTSUPP) && (!defined(ENOTSUP) || EOPNOTSUPP != ENOTSUP)
  case EOPNOTSUPP:
    return 23;
#endif
  case ELOOP:
  case EMLINK:
    return 24;
  case EBUSY:
    return 25;
#ifdef EHOSTUNREACH
  case EHOSTUNREACH:
    return 26;
#endif
#ifdef ENETUNREACH
  case ENETUNREACH:
    return 27;
#endif
#ifdef ENETDOWN
  case ENETDOWN:
    return 28;
#endif
  case EDEADLK:
    return 29;
#ifdef EDQUOT
  case EDQUOT:
    return 30;
#endif
#ifdef ETXTBSY
  case ETXTBSY:
    return 31;
#endif
  case E2BIG:
    return 32;
  case ESPIPE:
    return 33;
#ifdef ESTALE
  case ESTALE:
    return 34;
#endif
  case ENOMEM:
    return 35;
  default:
    return 3;
  }
}

/// The text of the OS error `code` in `out` (at most `cap` bytes), returning
/// its length. Works on WASI too.
int shiba_rt_strerror(int code, char *out, size_t cap) {
  char buffer[256];
  buffer[0] = 0;
#if defined(__GLIBC__) && defined(_GNU_SOURCE)
  const char *text = strerror_r(code, buffer, sizeof buffer);
  if (text != buffer) {
    snprintf(buffer, sizeof buffer, "%s", text);
  }
#elif defined(__wasi__)
  snprintf(buffer, sizeof buffer, "%s", strerror(code));
#elif defined(_WIN32)
  if (strerror_s(buffer, sizeof buffer, code) != 0) {
    buffer[0] = 0;
  }
#else
  if (strerror_r(code, buffer, sizeof buffer) != 0) {
    buffer[0] = 0;
  }
#endif
  size_t len = strlen(buffer);
  if (len > cap) {
    len = cap;
  }
  memcpy(out, buffer, len);
  return (int)len;
}

/// The value of `errno`, for `io::Error::last_os_error`.
int shiba_rt_errno(void) { return errno; }

/// The length of the longest well-formed UTF-8 prefix of the `len` bytes at
/// `ptr` (Rust's `Utf8Error::valid_up_to`). ASCII goes 16 bytes at a time.
size_t shiba_rt_utf8_valid_up_to(const unsigned char *ptr, size_t len) {
  size_t i = 0;
  while (i < len) {
    if (len - i >= 16) {
      uint64_t lo, hi;
      memcpy(&lo, ptr + i, 8);
      memcpy(&hi, ptr + i + 8, 8);
      if (((lo | hi) & 0x8080808080808080ULL) == 0) {
        i += 16;
        continue;
      }
    }
    unsigned char b = ptr[i];
    if (b < 0x80) {
      i++;
      continue;
    }
    // Width, and the range the second byte must fall in (Unicode table 3-7).
    size_t width;
    unsigned char low = 0x80, high = 0xBF;
    if (b >= 0xC2 && b <= 0xDF) {
      width = 2;
    } else if (b >= 0xE0 && b <= 0xEF) {
      width = 3;
      low = b == 0xE0 ? 0xA0 : 0x80;
      high = b == 0xED ? 0x9F : 0xBF;
    } else if (b >= 0xF0 && b <= 0xF4) {
      width = 4;
      low = b == 0xF0 ? 0x90 : 0x80;
      high = b == 0xF4 ? 0x8F : 0xBF;
    } else {
      return i;
    }
    if (len - i < width || ptr[i + 1] < low || ptr[i + 1] > high) {
      return i;
    }
    for (size_t k = 2; k < width; k++) {
      if ((ptr[i + k] & 0xC0) != 0x80) {
        return i;
      }
    }
    i += width;
  }
  return len;
}

/// The length of the maximal invalid subpart at `ptr` (Rust's
/// `Utf8Error::error_len`, but a truncated tail counts too): the bytes that
/// begin a well-formed sequence, at least 1. `len` is at least 1.
size_t shiba_rt_utf8_error_len(const unsigned char *ptr, size_t len) {
  unsigned char b = ptr[0];
  size_t width;
  unsigned char low = 0x80, high = 0xBF;
  if (b >= 0xC2 && b <= 0xDF) {
    width = 2;
  } else if (b >= 0xE0 && b <= 0xEF) {
    width = 3;
    low = b == 0xE0 ? 0xA0 : 0x80;
    high = b == 0xED ? 0x9F : 0xBF;
  } else if (b >= 0xF0 && b <= 0xF4) {
    width = 4;
    low = b == 0xF0 ? 0x90 : 0x80;
    high = b == 0xF4 ? 0x8F : 0xBF;
  } else {
    return 1;
  }
  if (len < 2 || ptr[1] < low || ptr[1] > high) {
    return 1;
  }
  size_t used = 2;
  while (used < width && used < len && (ptr[used] & 0xC0) == 0x80) {
    used++;
  }
  return used;
}

/// Whether the `len` bytes at `ptr` are well-formed UTF-8.
int shiba_rt_utf8_valid(const unsigned char *ptr, size_t len) {
  return shiba_rt_utf8_valid_up_to(ptr, len) == len;
}

/// Close the file descriptor `fd`.
void shiba_rt_close(int fd) { close(fd); }

/// `dup` `fd`, keeping the copy off 0-2 so a later `dup2` cannot clobber it.
/// Returns the new descriptor, or `-errno`.
int shiba_rt_dup_above_std(int fd) {
#if defined(__wasi__)
  (void)fd;
  return -ENOTSUP;
#else
  int copy = fcntl(fd, F_DUPFD_CLOEXEC, 3);
  return copy < 0 ? -errno : copy;
#endif
}

/// `dup2(oldfd, newfd)`: make `newfd` an alias of `oldfd`. Returns 0, or `-errno`.
int shiba_rt_dup2(int oldfd, int newfd) {
#if defined(__wasi__)
  (void)oldfd;
  (void)newfd;
  return -ENOTSUP;
#else
  return dup2(oldfd, newfd) < 0 ? -errno : 0;
#endif
}

/// Whether `fd` is open, without disturbing its flags.
int shiba_rt_fd_is_open(int fd) {
#if defined(__wasi__)
  (void)fd;
  return 0;
#else
  return fcntl(fd, F_GETFD) < 0 ? 0 : 1;
#endif
}

/* ---- terminal control ---- */
#if !defined(__wasi__) && (defined(__linux__) || defined(__APPLE__))
/// One saved setting per descriptor, for `shiba_rt_tty_raw`'s undo.
#define SHIBA_TTY_SLOTS 16
static struct termios shiba_tty_saved[SHIBA_TTY_SLOTS];
/// Which terminal it was, as a descriptor may be used again for another.
static dev_t shiba_tty_device[SHIBA_TTY_SLOTS];
/// Whether another process group had the terminal in front then. Such a
/// descriptor is put back at any time, though a third program may be in front.
static int shiba_tty_behind[SHIBA_TTY_SLOTS];
/// 0, or how many descriptors were made raw up to this one.
static unsigned shiba_tty_raw_now[SHIBA_TTY_SLOTS];
static unsigned shiba_tty_raw_count;
/// For the two calls a guard makes. The death paths do not take it: a signal
/// handler may run them while the thread below it holds it. A handler must not
/// drop a guard.
static pthread_mutex_t shiba_tty_lock = PTHREAD_MUTEX_INITIALIZER;

/// Whether another process group has the terminal `fd` in front. A terminal
/// that is not the process's own has none (-1).
static int shiba_tty_is_behind(int fd) {
  pid_t front = tcgetpgrp(fd);
  return front > 0 && front != getpgrp();
}

/// Wait until what was written is read: the calls under the lock would do so, and
/// guards of other terminals with them.
static void shiba_tty_lock_drained(int fd) {
  while (tcdrain(fd) != 0 && errno == EINTR) {
  }
  pthread_mutex_lock(&shiba_tty_lock);
}

static int shiba_tty_make_raw(int fd) {
  if (shiba_tty_raw_now[fd]) {
    return 0;
  }
  struct termios current;
  if (tcgetattr(fd, &current) != 0) {
    return -errno;
  }
  struct termios raw = current;
  // cfmakeraw(3)'s set, spelled out: wasi-libc has no cfmakeraw and the BSD
  // and GNU `IXON`/`OPOST` bits are not the same word.
  raw.c_iflag &=
      (tcflag_t) ~(IGNBRK | BRKINT | PARMRK | ISTRIP | INLCR | IGNCR | ICRNL | IXON);
  raw.c_oflag &= (tcflag_t) ~OPOST;
  raw.c_lflag &= (tcflag_t) ~(ECHO | ECHONL | ICANON | ISIG | IEXTEN);
  raw.c_cflag &= (tcflag_t) ~(CSIZE | PARENB);
  raw.c_cflag |= CS8;
  raw.c_cc[VMIN] = 1;
  raw.c_cc[VTIME] = 0;
  if (tcsetattr(fd, TCSAFLUSH, &raw) != 0) {
    return -errno;
  }
  struct stat file;
  shiba_tty_device[fd] = fstat(fd, &file) == 0 ? file.st_rdev : 0;
  shiba_tty_behind[fd] = shiba_tty_is_behind(fd);
  shiba_tty_saved[fd] = current;
  unsigned count = __atomic_add_fetch(&shiba_tty_raw_count, 1, __ATOMIC_RELAXED);
  // Last: a signal handler that sees it uses the rest.
  __atomic_store_n(&shiba_tty_raw_now[fd], count, __ATOMIC_RELEASE);
  return 0;
}

/// Put `fd` in raw mode, remembering the settings to undo it. Idempotent, so a
/// nested `RawMode::enable` does not save raw settings as the original.
/// Returns 0, or `-errno`.
int shiba_rt_tty_raw(int fd) {
  if (fd < 0 || fd >= SHIBA_TTY_SLOTS) {
    return -ENOTTY;
  }
  if (shiba_tty_raw_now[fd]) {
    return 0;
  }
  shiba_tty_lock_drained(fd);
  int code = shiba_tty_make_raw(fd);
  pthread_mutex_unlock(&shiba_tty_lock);
  return code;
}

/// The descriptor made raw next after `fd` that still is the same terminal, or -1.
static int shiba_tty_next(int fd) {
  int next = -1;
  for (int at = 0; at < SHIBA_TTY_SLOTS; at++) {
    struct stat file;
    if (shiba_tty_raw_now[at] > shiba_tty_raw_now[fd] && shiba_tty_device[fd] != 0 &&
        shiba_tty_device[at] == shiba_tty_device[fd] &&
        (next < 0 || shiba_tty_raw_now[at] < shiba_tty_raw_now[next]) &&
        fstat(at, &file) == 0 && file.st_rdev == shiba_tty_device[at]) {
      next = at;
    }
  }
  return next;
}

/// Set what `fd` had before, once what was written is read.
static int shiba_tty_put_back(int fd) {
  int code;
  do {
    code = tcsetattr(fd, TCSAFLUSH, &shiba_tty_saved[fd]) == 0 ? 0 : -errno;
  } while (code == -EINTR);
  // Only now: a signal handler or a thread may end the process while this waits.
  shiba_tty_raw_now[fd] = 0;
  return code;
}

/// Put `fd` back the way it was. 0 when it was not raw. A terminal that is raw
/// under two descriptors stays so until both are put back, in any order.
int shiba_rt_tty_restore(int fd) {
  if (fd < 0 || fd >= SHIBA_TTY_SLOTS || !shiba_tty_raw_now[fd]) {
    return 0;
  }
  int code = 0;
  shiba_tty_lock_drained(fd);
  if (shiba_tty_raw_now[fd]) {
    int next = shiba_tty_next(fd);
    if (next < 0) {
      code = shiba_tty_put_back(fd);
    } else {
      // That one saved settings that were raw already. It must stay open: only
      // it can put them back now.
      shiba_tty_behind[next] |= shiba_tty_behind[fd];
      shiba_tty_saved[next] = shiba_tty_saved[fd];
      __atomic_store_n(&shiba_tty_raw_now[fd], 0, __ATOMIC_RELEASE);
    }
  }
  pthread_mutex_unlock(&shiba_tty_lock);
  return code;
}

/// Put every raw descriptor back: the panic, abort and exit paths. A signal
/// handler may run it, so it calls only what is safe there.
void shiba_rt_tty_restore_all(int drain) {
  // The kernel stops a background process that sets its terminal, unless it
  // blocks SIGTTOU.
  sigset_t stop, before;
  sigemptyset(&stop);
  sigaddset(&stop, SIGTTOU);
  pthread_sigmask(SIG_BLOCK, &stop, &before);
  // The last one made raw comes first: two may be the same terminal, and the
  // later one has saved settings that were raw already.
  for (unsigned below = UINT_MAX;;) {
    int fd = -1;
    unsigned last = 0;
    for (int at = 0; at < SHIBA_TTY_SLOTS; at++) {
      if (shiba_tty_raw_now[at] > last && shiba_tty_raw_now[at] < below) {
        fd = at;
        last = shiba_tty_raw_now[at];
      }
    }
    if (fd < 0) {
      break;
    }
    below = last;
    struct stat file;
    if (fstat(fd, &file) != 0 || file.st_rdev != shiba_tty_device[fd]) {
      continue;
    }
    // One that another process group has taken over has that one's settings.
    if (!shiba_tty_behind[fd] && shiba_tty_is_behind(fd)) {
      continue;
    }
    if (drain) {
      (void)shiba_tty_put_back(fd);
    } else {
      (void)tcsetattr(fd, TCSANOW, &shiba_tty_saved[fd]);
      // What was typed for the program is not left for the shell.
      (void)tcflush(fd, TCIFLUSH);
      shiba_tty_raw_now[fd] = 0;
    }
  }
  pthread_sigmask(SIG_SETMASK, &before, NULL);
}
/// The terminal's size into `*rows` and `*cols`. Returns 0, or `-errno`.
int shiba_rt_tty_size(int fd, int *rows, int *cols) {
  struct winsize size;
  if (ioctl(fd, TIOCGWINSZ, &size) != 0) {
    return -errno;
  }
  *rows = (int)size.ws_row;
  *cols = (int)size.ws_col;
  return 0;
}

/// Set the terminal's size. On the master this also signals the slave's
/// foreground group with `SIGWINCH`, which is how a resize reaches a TUI.
/// Returns 0, or `-errno`.
int shiba_rt_tty_set_size(int fd, int rows, int cols) {
  struct winsize size;
  memset(&size, 0, sizeof size);
  size.ws_row = (unsigned short)rows;
  size.ws_col = (unsigned short)cols;
  return ioctl(fd, TIOCSWINSZ, &size) == 0 ? 0 : -errno;
}
#elif defined(_WIN32)
// The console (win/fd.c): raw mode as console modes with VT input and output;
// resizes reach a program as a polled `WindowChange` (win/sys.c).
int shiba_rt_tty_raw(int fd) {
  return shiba_win_tty_raw(fd) == 0 ? 0 : -errno;
}
int shiba_rt_tty_restore(int fd) {
  return shiba_win_tty_restore(fd) == 0 ? 0 : -errno;
}
void shiba_rt_tty_restore_all(int drain) {
  (void)drain; // A console holds nothing back.
  shiba_win_tty_restore_all();
}
int shiba_rt_tty_size(int fd, int *rows, int *cols) {
  return shiba_win_tty_size(fd, rows, cols) == 0 ? 0 : -errno;
}
int shiba_rt_tty_set_size(int fd, int rows, int cols) {
  // A pseudo-terminal master resizes its console; anything else has no
  // size to set, which the caller sees as `-ENOTSUP`.
  int code = shiba_win_pty_resize(fd, rows, cols);
  return code == -ENOTTY ? -ENOTSUP : code;
}
#else
int shiba_rt_tty_raw(int fd) {
  (void)fd;
  return -ENOTSUP;
}
int shiba_rt_tty_restore(int fd) {
  (void)fd;
  return 0;
}
void shiba_rt_tty_restore_all(int drain) { (void)drain; }
int shiba_rt_tty_size(int fd, int *rows, int *cols) {
#ifdef _WIN32
  // Unreachable: the _WIN32 branch above.
  return shiba_win_tty_size(fd, rows, cols) == 0 ? 0 : -errno;
#else
  (void)fd, (void)rows, (void)cols;
  return -ENOTSUP;
#endif
}
int shiba_rt_tty_set_size(int fd, int rows, int cols) {
  (void)fd, (void)rows, (void)cols;
  return -ENOTSUP;
}
#endif

/// Read up to `length` bytes from `fd`, waiting at most `timeout_ms` (-1
/// forever) for the first. Returns the count, 0 on timeout, or `-errno`.
///
/// `poll` rather than `O_NONBLOCK`: a descriptor the program does not own — a
/// terminal it inherited — must not have its flags changed.
int shiba_rt_read_timeout(int fd, void *buffer, size_t length, int timeout_ms) {
  struct pollfd waiting;
  waiting.fd = fd;
  waiting.events = POLLIN;
  waiting.revents = 0;
  int ready;
  SHIBA_BLOCKING(do {
    ready = poll(&waiting, 1, timeout_ms);
  } while (ready < 0 && errno == EINTR));
  if (ready < 0) {
    return -errno;
  }
  if (ready == 0) {
    return 0;
  }
  ssize_t got;
  do {
    got = read(fd, buffer, length);
  } while (got < 0 && errno == EINTR);
  return got < 0 ? (int)-errno : (int)got;
}

/// Stop the program with `code`.
_Noreturn void shiba_rt_exit(int code) {
  shiba_rt_program_ends();
  shiba_rt_tty_restore_all(1);
  // This flushes C's files. `fflush(NULL)` would wait for a thread that reads one.
  exit(code);
}

/// `std::process::abort`.
_Noreturn void shiba_rt_abort(void) { shiba_rt_die(); }

// Set by `heap.c`, in a program that uses `std::alloc::heap`: what to tell of
// each block. Both are NULL otherwise. While they are set every block is
// malloc's, so only the calls to malloc look at them.
void (*shiba_rt_heap_added)(void *ptr, size_t size) = NULL;
size_t (*shiba_rt_heap_removed)(void *ptr) = NULL;

/// `ptr`, a new block of `size` bytes or NULL, once it is counted.
__attribute__((noinline, cold)) static void *counted(void *ptr, size_t size) {
  if (ptr != NULL) {
    shiba_rt_heap_added(ptr, size);
  }
  return ptr;
}

/// `malloc`, as a tail call when nothing counts.
static inline void *system_alloc(size_t size) {
  if (__builtin_expect(shiba_rt_heap_added != NULL, 0)) {
    return counted(malloc(size), size);
  }
  return malloc(size);
}

/// `free` of a block that is malloc's.
__attribute__((noinline, cold)) static void uncounted_free(void *ptr) {
  shiba_rt_heap_removed(ptr);
  free(ptr);
}

// Small-block cache: blocks of up to SMALL_MAX bytes come from one reserved
// region, a slice per 16-byte class. `shiba_rt_free` knows them by address
// and keeps them on a per-thread list; they never go back to malloc. Off
// under ASan (it must see every block) and on wasm (no mmap). On Windows the
// regions are reserved, and each piece is committed as it is handed out
// (`COMMIT`): there is no overcommit.
#if defined(__has_feature)
#if __has_feature(address_sanitizer)
#define SHIBA_NO_SMALL 1
#endif
#endif
#if defined(__SANITIZE_ADDRESS__) || defined(__wasi__)
#define SHIBA_NO_SMALL 1
#endif

#ifdef _WIN32
#define COMMIT(at, len) shiba_win_commit((at), (len))
#else
#define COMMIT(at, len) 1
#endif

#ifndef SHIBA_NO_SMALL
#include <sys/mman.h>

#define SMALL_CLASSES 8
#define SMALL_MAX (SMALL_CLASSES * 16)
#define SMALL_SLICE_SHIFT 28
#define SMALL_CHUNK ((size_t)64 << 10)

typedef struct {
  void *free[SMALL_CLASSES];
  char *bump[SMALL_CLASSES];
  char *end[SMALL_CLASSES];
} small_cache;

static __thread small_cache cache;
static uintptr_t small_base = 0;
// 0 until the region exists, so no address is in it.
static uintptr_t small_span = 0;
static size_t small_next[SMALL_CLASSES];
// Lists left by threads that exited, one for each: the first block of a list
// holds the next block and then the next list. A thread takes one at a time, so
// it hoards no memory and none is walked.
static void **small_orphans[SMALL_CLASSES];
// The unused rest of a chunk such a thread had, written at its own start: the
// smallest block has room for it.
typedef struct small_rest {
  struct small_rest *next;
  char *end;
} small_rest;
static small_rest *small_rests[SMALL_CLASSES];
static pthread_mutex_t small_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_once_t small_once = PTHREAD_ONCE_INIT;

/// Leave a reserved region out of core dumps: one sent to a program holds
/// every untouched page as zeros, tens of gigabytes here.
static void no_dump(void *region, size_t span) {
#ifdef MADV_DONTDUMP
  madvise(region, span, MADV_DONTDUMP);
#else
  (void)region;
  (void)span;
#endif
}

static void small_init(void) {
  if (shiba_rt_heap_added != NULL) {
    return;
  }
  size_t span = (size_t)SMALL_CLASSES << SMALL_SLICE_SHIFT;
  void *region = mmap(NULL, span, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANON | MAP_NORESERVE, -1, 0);
  if (region == MAP_FAILED) {
    return;
  }
  no_dump(region, span);
  small_base = (uintptr_t)region;
  __atomic_store_n(&small_span, span, __ATOMIC_RELEASE);
}

/// A block of class `c` when this thread's list is empty.
__attribute__((noinline)) static void *small_refill(size_t c, size_t size) {
  small_cache *t = &cache;
  size_t step = (c + 1) * 16;
  if (t->bump[c] != t->end[c]) {
    void *block = t->bump[c];
    t->bump[c] += step;
    return block;
  }
  if (__atomic_load_n(&small_orphans[c], __ATOMIC_RELAXED) != NULL) {
    pthread_mutex_lock(&small_lock);
    void **list = small_orphans[c];
    if (list != NULL) {
      __atomic_store_n(&small_orphans[c], (void **)list[1], __ATOMIC_RELAXED);
    }
    pthread_mutex_unlock(&small_lock);
    if (list != NULL) {
      t->free[c] = list[0];
      return list;
    }
  }
  if (__atomic_load_n(&small_rests[c], __ATOMIC_RELAXED) != NULL) {
    pthread_mutex_lock(&small_lock);
    small_rest *rest = small_rests[c];
    if (rest != NULL) {
      __atomic_store_n(&small_rests[c], rest->next, __ATOMIC_RELAXED);
    }
    pthread_mutex_unlock(&small_lock);
    if (rest != NULL) {
      t->end[c] = rest->end;
      t->bump[c] = (char *)rest + step;
      return rest;
    }
  }
  pthread_once(&small_once, small_init);
  if (small_span == 0) {
    return system_alloc(size);
  }
  size_t at = __atomic_fetch_add(&small_next[c], SMALL_CHUNK, __ATOMIC_RELAXED);
  if (at + SMALL_CHUNK > ((size_t)1 << SMALL_SLICE_SHIFT)) {
    return malloc(size);
  }
  char *chunk = (char *)small_base + (c << SMALL_SLICE_SHIFT) + at;
  if (!COMMIT(chunk, SMALL_CHUNK)) {
    return malloc(size);
  }
  t->bump[c] = chunk + step;
  t->end[c] = chunk + SMALL_CHUNK / step * step;
  return chunk;
}

static inline void *small_alloc(size_t size) {
  size_t c = (size - 1) >> 4;
  void *block = cache.free[c];
  if (block != NULL) {
    cache.free[c] = *(void **)block;
    return block;
  }
  return small_refill(c, size);
}

/// The class of `ptr`, or SMALL_CLASSES when malloc owns it.
static inline size_t small_class(void *ptr) {
  uintptr_t off = (uintptr_t)ptr - small_base;
  if (off < __atomic_load_n(&small_span, __ATOMIC_ACQUIRE)) {
    return off >> SMALL_SLICE_SHIFT;
  }
  return SMALL_CLASSES;
}

static inline void small_free(void *ptr, size_t c) {
  *(void **)ptr = cache.free[c];
  cache.free[c] = ptr;
}

void shiba_rt_alloc_trim(int system);

/// Hand the exiting thread's free lists and unused chunks to the other threads.
void shiba_rt_small_release(void) {
  shiba_rt_alloc_trim(0);
  for (size_t c = 0; c < SMALL_CLASSES; c++) {
    if (cache.bump[c] != cache.end[c]) {
      small_rest *rest = (small_rest *)cache.bump[c];
      rest->end = cache.end[c];
      pthread_mutex_lock(&small_lock);
      rest->next = small_rests[c];
      __atomic_store_n(&small_rests[c], rest, __ATOMIC_RELAXED);
      pthread_mutex_unlock(&small_lock);
      cache.bump[c] = cache.end[c];
    }
    void **list = (void **)cache.free[c];
    if (list == NULL) {
      continue;
    }
    pthread_mutex_lock(&small_lock);
    list[1] = small_orphans[c];
    __atomic_store_n(&small_orphans[c], list, __ATOMIC_RELAXED);
    pthread_mutex_unlock(&small_lock);
    cache.free[c] = NULL;
  }
}
#else
void shiba_rt_small_release(void) {}
#endif

// Large blocks: one of LARGE_MIN..=SLOT bytes gets a SLOT of address space
// in one reserved region, so a `Vec` or `String` that doubles grows in place:
// no copy and no allocator lock. A freed slot stays with the thread (at most
// LARGE_KEEP of them, LARGE_BYTES touched); past that, and when the thread
// exits or calls `shiba_rt_alloc_trim`, its pages go back to the OS and the
// slot to a shared list. A block over SLOT is mapped and unmapped by the
// runtime: macOS keeps a freed large malloc block's pages resident. `leaks`
// sees neither kind; `SHIBA_MALLOC=system` leaves both to malloc.

// Set by the first `shiba_rt_thread_spawn`.
int shiba_rt_threaded = 0;
#if !defined(SHIBA_NO_SMALL) && (defined(__APPLE__) || defined(__GLIBC__) || defined(_WIN32))
#define SHIBA_LARGE 1
#ifdef __GLIBC__
#include <malloc.h>
#define large_size(ptr) malloc_usable_size(ptr)
#elif defined(_WIN32)
#define large_size(ptr) _msize(ptr)
#else
#define large_size(ptr) malloc_size(ptr)
#endif
#define SLOT_SHIFT 20
#define SLOT ((size_t)1 << SLOT_SHIFT)
#define SLOT_COUNT ((size_t)1 << 15)
#define LARGE_MIN ((size_t)32 << 10)
#define LARGE_KEEP 8
#define LARGE_BYTES ((size_t)4 << 20)

static uintptr_t slot_base = 0;
// 0 until the region exists, so no address is in it.
static uintptr_t slot_span = 0;
// Bytes each slot's block may have touched.
static uint32_t *slot_used;
// Slots whose pages were returned, and the next never-used slot.
static uint32_t *slot_clean;
static size_t slot_clean_count = 0;
static size_t slot_next = 0;
static pthread_mutex_t slot_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_once_t slot_once = PTHREAD_ONCE_INIT;

typedef struct {
  void *free;
  size_t count;
  size_t bytes;
} slot_cache;

static __thread slot_cache kept;

static void slot_init(void) {
  const char *mode = getenv("SHIBA_MALLOC");
  if (shiba_rt_heap_added != NULL || (mode != NULL && strcmp(mode, "system") == 0)) {
    return;
  }
  size_t span = SLOT_COUNT << SLOT_SHIFT;
  size_t meta = SLOT_COUNT * 2 * sizeof(uint32_t);
  void *table = mmap(NULL, meta, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
  if (table == MAP_FAILED) {
    return;
  }
  // Aligned to SLOT, so a slot never straddles a large page.
  void *region = mmap(NULL, span + SLOT, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANON | MAP_NORESERVE, -1, 0);
  if (region == MAP_FAILED) {
    munmap(table, meta);
    return;
  }
  no_dump(region, span + SLOT);
  slot_used = table;
  slot_clean = slot_used + SLOT_COUNT;
  slot_base = ((uintptr_t)region + SLOT - 1) & ~(SLOT - 1);
  __atomic_store_n(&slot_span, span, __ATOMIC_RELEASE);
}

/// The slot `ptr` starts, or SLOT_COUNT when malloc owns it.
static inline size_t slot_of(void *ptr) {
  // `slot_span` first: its release store publishes `slot_base`.
  uintptr_t span = __atomic_load_n(&slot_span, __ATOMIC_ACQUIRE);
  uintptr_t off = (uintptr_t)ptr - slot_base;
  if (off < span) {
    return off >> SLOT_SHIFT;
  }
  return SLOT_COUNT;
}

/// A slot for `size` bytes when this thread keeps none; NULL when none is left.
__attribute__((noinline)) static void *slot_fresh(size_t size) {
  pthread_once(&slot_once, slot_init);
  if (slot_span == 0) {
    return NULL;
  }
  size_t i = SLOT_COUNT;
  if (__atomic_load_n(&slot_clean_count, __ATOMIC_RELAXED) != 0) {
    pthread_mutex_lock(&slot_lock);
    if (slot_clean_count != 0) {
      i = slot_clean[--slot_clean_count];
    }
    pthread_mutex_unlock(&slot_lock);
  }
  if (i == SLOT_COUNT) {
    i = __atomic_fetch_add(&slot_next, 1, __ATOMIC_RELAXED);
    if (i >= SLOT_COUNT) {
      return NULL;
    }
  }
  void *block = (void *)(slot_base + (i << SLOT_SHIFT));
  // The whole slot, since the block grows in place up to its end.
  if (!COMMIT(block, SLOT)) {
    pthread_mutex_lock(&slot_lock);
    slot_clean[slot_clean_count++] = (uint32_t)i;
    pthread_mutex_unlock(&slot_lock);
    return NULL;
  }
  slot_used[i] = (uint32_t)size;
  return block;
}

static inline void *slot_alloc(size_t size) {
  void *block = kept.free;
  if (block == NULL) {
    return slot_fresh(size);
  }
  kept.free = *(void **)block;
  size_t i = slot_of(block);
  kept.count--;
  kept.bytes -= slot_used[i];
  if (slot_used[i] < size) {
    slot_used[i] = (uint32_t)size;
  }
  return block;
}

/// Return slot `i`'s pages to the OS and the slot to the shared list.
__attribute__((noinline)) static void slot_release(size_t i) {
  void *block = (void *)(slot_base + (i << SLOT_SHIFT));
  size_t page = (size_t)getpagesize();
  size_t used = ((size_t)slot_used[i] + page - 1) & ~(page - 1);
#ifdef __APPLE__
  // macOS keeps `madvise`d pages in the resident size; a new mapping drops them.
  mmap(block, used, PROT_READ | PROT_WRITE, MAP_FIXED | MAP_PRIVATE | MAP_ANON, -1, 0);
#else
  madvise(block, used, MADV_DONTNEED);
#endif
  slot_used[i] = 0;
  pthread_mutex_lock(&slot_lock);
  slot_clean[slot_clean_count++] = (uint32_t)i;
  pthread_mutex_unlock(&slot_lock);
}

static inline void slot_free(void *ptr, size_t i) {
  if (kept.count >= LARGE_KEEP || kept.bytes + slot_used[i] > LARGE_BYTES) {
    slot_release(i);
    return;
  }
  *(void **)ptr = kept.free;
  kept.free = ptr;
  kept.count++;
  kept.bytes += slot_used[i];
}

// Huge blocks: address -> mapped length and bytes in use, open addressing,
// under `huge_lock`. A block maps four times what it asked for, untouched, so
// a growing `Vec` mostly stays where it is.
#define HUGE_TABLE 4096
static struct {
  uintptr_t at;
  size_t len;
  size_t used;
} huge_table[HUGE_TABLE];
static size_t huge_count = 0;
static pthread_mutex_t huge_lock = PTHREAD_MUTEX_INITIALIZER;

// A freed huge block kept for the next request of its size, so a
// repeated large decode reuses resident pages instead of tearing the mapping
// down and faulting a fresh one every call. Bounded: HUGE_KEEP blocks and
// HUGE_KEEP_BYTES in total; a block past either goes back to the OS.
#define HUGE_KEEP 2
// The mapped length is up to four times the request, so the cap has to hold
// the overmapped block a 24 MiB decode asks for (96 MiB) or the cache never
// engages on exactly the case it is for.
#define HUGE_KEEP_BYTES ((size_t)128 << 20)
static struct {
  void *block;
  size_t len;
} huge_kept[HUGE_KEEP];
static size_t huge_kept_count = 0;
static size_t huge_kept_bytes = 0;

/// A kept block of at least `exact` bytes, with its mapped length in `*len`.
static void *huge_take(size_t exact, size_t *len) {
  if (__atomic_load_n(&huge_kept_count, __ATOMIC_RELAXED) == 0) {
    return NULL;
  }
  pthread_mutex_lock(&huge_lock);
  for (size_t i = 0; i < huge_kept_count; i++) {
    if (huge_kept[i].len >= exact) {
      void *block = huge_kept[i].block;
      *len = huge_kept[i].len;
      huge_kept_bytes -= huge_kept[i].len;
      huge_kept[i] = huge_kept[--huge_kept_count];
      pthread_mutex_unlock(&huge_lock);
      return block;
    }
  }
  pthread_mutex_unlock(&huge_lock);
  return NULL;
}

/// Keep `block` of `len` bytes for reuse when the cache has room. Returns 0
/// when it does not, so the caller unmaps it.
///
/// A kept block stays resident: that is the whole point, since the pages a
/// decode wrote are the ones the next decode faults in. Only a block past the
/// cap goes back to the OS.
static int huge_keep(void *block, size_t len) {
  pthread_mutex_lock(&huge_lock);
  if (huge_kept_count >= HUGE_KEEP || huge_kept_bytes + len > HUGE_KEEP_BYTES) {
    pthread_mutex_unlock(&huge_lock);
    return 0;
  }
  huge_kept[huge_kept_count].block = block;
  huge_kept[huge_kept_count].len = len;
  huge_kept_count++;
  huge_kept_bytes += len;
  pthread_mutex_unlock(&huge_lock);
  return 1;
}

static inline size_t huge_home(uintptr_t at) {
  return (size_t)(((at >> 14) * 0x9E3779B97F4A7C15ull) >> 52);
}

/// Put a block in the table, which has room. The caller holds `huge_lock`.
static void huge_enter_locked(void *block, size_t len, size_t used) {
  size_t h = huge_home((uintptr_t)block);
  while (huge_table[h].at != 0) {
    h = (h + 1) & (HUGE_TABLE - 1);
  }
  huge_table[h].at = (uintptr_t)block;
  huge_table[h].len = len;
  huge_table[h].used = used;
  __atomic_store_n(&huge_count, huge_count + 1, __ATOMIC_RELAXED);
}

/// `size` fresh bytes of the runtime's own, zeroed when `zeroed`, or NULL.
__attribute__((noinline)) static void *huge_alloc(size_t size, int zeroed) {
  pthread_once(&slot_once, slot_init);
  if (slot_span == 0) {
    return NULL;
  }
  size_t page = (size_t)getpagesize();
  size_t exact;
  if (size > (size_t)PTRDIFF_MAX || __builtin_add_overflow(size, page - 1, &exact)) {
    return NULL;
  }
  exact &= ~(page - 1);
  // A block this size was just freed, so take it back with its pages
  // still resident rather than mapping (and faulting) fresh ones.
  size_t len = 0;
  void *block = huge_take(exact, &len);
  int reused = block != NULL;
  if (!reused) {
    // Four times when that fits, else the exact size.
    if (__builtin_mul_overflow(exact, (size_t)4, &len) || len > (size_t)PTRDIFF_MAX) {
      len = exact;
    }
    block = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON | MAP_NORESERVE, -1, 0);
    if (block == MAP_FAILED && len != exact) {
      len = exact;
      block = mmap(NULL, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON | MAP_NORESERVE, -1, 0);
    }
    if (block == MAP_FAILED) {
      return NULL;
    }
  }
  // Windows: what the request needs now; growing in place commits the rest
  // (`shiba_rt_realloc`).
  if (!COMMIT(block, exact)) {
    munmap(block, len);
    return NULL;
  }
  pthread_mutex_lock(&huge_lock);
  if (huge_count * 2 >= HUGE_TABLE) {
    pthread_mutex_unlock(&huge_lock);
    munmap(block, len);
    return NULL;
  }
  huge_enter_locked(block, len, size);
  pthread_mutex_unlock(&huge_lock);
  if (reused && zeroed) {
    // Its pages still hold what the last owner wrote.
    memset(block, 0, size);
  }
  return block;
}

/// The mapped length of `ptr` when it is a huge block, else 0, and in `*used`
/// its bytes in use, first raised to `grow` when that fits.
static inline size_t huge_len(void *ptr, size_t grow, size_t *used) {
  if (((uintptr_t)ptr & 4095) != 0 || __atomic_load_n(&huge_count, __ATOMIC_RELAXED) == 0) {
    return 0;
  }
  size_t len = 0;
  pthread_mutex_lock(&huge_lock);
  for (size_t h = huge_home((uintptr_t)ptr); huge_table[h].at != 0; h = (h + 1) & (HUGE_TABLE - 1)) {
    if (huge_table[h].at == (uintptr_t)ptr) {
      len = huge_table[h].len;
      if (grow <= len && grow > huge_table[h].used) {
        huge_table[h].used = grow;
      }
      *used = huge_table[h].used;
      break;
    }
  }
  pthread_mutex_unlock(&huge_lock);
  return len;
}

/// Take `ptr` out of the table; its pages stay mapped.
static void huge_forget(void *ptr) {
  pthread_mutex_lock(&huge_lock);
  size_t h = huge_home((uintptr_t)ptr);
  while (huge_table[h].at != (uintptr_t)ptr) {
    h = (h + 1) & (HUGE_TABLE - 1);
  }
  // Backward-shift deletion keeps every probe chain unbroken.
  for (size_t next = (h + 1) & (HUGE_TABLE - 1); huge_table[next].at != 0;
       next = (next + 1) & (HUGE_TABLE - 1)) {
    size_t home = huge_home(huge_table[next].at);
    if (((next - home) & (HUGE_TABLE - 1)) >= ((next - h) & (HUGE_TABLE - 1))) {
      huge_table[h] = huge_table[next];
      h = next;
    }
  }
  huge_table[h].at = 0;
  __atomic_store_n(&huge_count, huge_count - 1, __ATOMIC_RELAXED);
  pthread_mutex_unlock(&huge_lock);
}

static void huge_free(void *ptr, size_t len) {
  huge_forget(ptr);
  if (!huge_keep(ptr, len)) {
    munmap(ptr, len);
  }
}

/// The huge block `ptr` of `len` mapped bytes, `used` of them in use, in a
/// new place with room for `size`: its pages move, nothing is copied. NULL,
/// with `ptr` as it was, when the system cannot.
static void *huge_grow(void *ptr, size_t size, size_t used, size_t len) {
#ifdef __linux__
  size_t page = (size_t)getpagesize();
  size_t exact, room;
  if (size > (size_t)PTRDIFF_MAX || __builtin_add_overflow(size, page - 1, &exact)) {
    return NULL;
  }
  exact &= ~(page - 1);
  if (__builtin_mul_overflow(exact, (size_t)4, &room) || room > (size_t)PTRDIFF_MAX) {
    room = exact;
  }
  // Out of the table first: once moved, another thread may map the old address.
  huge_forget(ptr);
  void *moved = mremap(ptr, len, room, MREMAP_MAYMOVE);
  if (moved == MAP_FAILED && room != exact) {
    room = exact;
    moved = mremap(ptr, len, room, MREMAP_MAYMOVE);
  }
  int failed = moved == MAP_FAILED;
  pthread_mutex_lock(&huge_lock);
  huge_enter_locked(failed ? ptr : moved, failed ? len : room, failed ? used : size);
  pthread_mutex_unlock(&huge_lock);
  return failed ? NULL : moved;
#elif defined(__APPLE__)
  void *moved = huge_alloc(size, 0);
  if (moved == NULL) {
    return NULL;
  }
  size_t page = (size_t)getpagesize();
  mach_vm_address_t at = (mach_vm_address_t)(uintptr_t)moved;
  vm_prot_t now, most;
  if (mach_vm_remap(mach_task_self(), &at, (used + page - 1) & ~(page - 1), 0,
                    VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE, mach_task_self(),
                    (mach_vm_address_t)(uintptr_t)ptr, FALSE, &now, &most,
                    VM_INHERIT_COPY) != KERN_SUCCESS) {
    memcpy(moved, ptr, used);
  }
  huge_forget(ptr);
  munmap(ptr, len);
  return moved;
#else
  (void)ptr, (void)size, (void)used, (void)len;
  return NULL;
#endif
}

static void large_release(void) {
  void *block = kept.free;
  while (block != NULL) {
    void *next = *(void **)block;
    slot_release(slot_of(block));
    block = next;
  }
  kept.free = NULL;
  kept.count = 0;
  kept.bytes = 0;
  // The kept huge blocks go back to the OS with the slots.
  pthread_mutex_lock(&huge_lock);
  void *blocks[HUGE_KEEP];
  size_t lens[HUGE_KEEP];
  size_t count = huge_kept_count;
  for (size_t i = 0; i < count; i++) {
    blocks[i] = huge_kept[i].block;
    lens[i] = huge_kept[i].len;
  }
  huge_kept_count = 0;
  huge_kept_bytes = 0;
  pthread_mutex_unlock(&huge_lock);
  for (size_t i = 0; i < count; i++) {
    munmap(blocks[i], lens[i]);
  }
}
#endif

/// Free the large blocks this thread keeps for reuse; with `system` set, also
/// ask the system allocator to return the free memory it holds to the OS.
void shiba_rt_alloc_trim(int system) {
#ifdef SHIBA_LARGE
  large_release();
#endif
  if (system) {
#if defined(__APPLE__)
    malloc_zone_pressure_relief(NULL, 0);
#elif defined(__GLIBC__)
    malloc_trim(0);
#endif
  }
}

/// `size` bytes aligned to `align`, or NULL when the allocator cannot.
void *shiba_rt_alloc(size_t size, size_t align) {
#ifndef SHIBA_NO_SMALL
  if (size - 1 < SMALL_MAX && align <= 16) {
    return small_alloc(size);
  }
#endif
  if (align < sizeof(void *)) {
    align = sizeof(void *);
  }
  if ((align & (align - 1)) != 0) {
    return NULL;
  }
  if (size == 0) {
    size = 1;
  }
  // `malloc` already returns memory aligned to 16 on every supported target,
  // and it is faster than `posix_memalign` for that common case.
  if (align <= 16) {
#ifdef SHIBA_LARGE
    if (size >= LARGE_MIN) {
      void *block = size <= SLOT ? slot_alloc(size) : huge_alloc(size, 0);
      if (block != NULL) {
        return block;
      }
    }
#endif
    return system_alloc(size);
  }
  void *ptr = NULL;
  if (posix_memalign(&ptr, align, size) != 0) {
    return NULL;
  }
  return shiba_rt_heap_added != NULL ? counted(ptr, size) : ptr;
}

/// Resize `ptr` to `size` bytes, or NULL when the allocator cannot (the old
/// block then stays valid). POSIX has no aligned `realloc`, so an alignment
/// above what `malloc` guarantees copies, and the old size is the caller's.
void shiba_rt_free(void *ptr);
void *shiba_rt_realloc(void *ptr, size_t old_size, size_t size, size_t align) {
  if (align <= 16 && (align & (align - 1)) == 0) {
    if (ptr == NULL) {
      return shiba_rt_alloc(size, align);
    }
    if (shiba_rt_heap_removed != NULL) {
      // Before the call: another thread may get the old address at once.
      size_t had = shiba_rt_heap_removed(ptr);
      void *fresh = realloc(ptr, size == 0 ? 1 : size);
      counted(fresh != NULL ? fresh : ptr, fresh != NULL ? size : had);
      return fresh;
    }
#ifndef SHIBA_NO_SMALL
    size_t c = small_class(ptr);
    if (c < SMALL_CLASSES) {
      size_t have = (c + 1) * 16;
      if (size <= have) {
        return ptr;
      }
      void *fresh = shiba_rt_alloc(size, align);
      if (fresh != NULL) {
        memcpy(fresh, ptr, have < size ? have : size);
        small_free(ptr, c);
      }
      return fresh;
    }
#endif
#ifdef SHIBA_LARGE
    size_t s = slot_of(ptr);
    if (s < SLOT_COUNT) {
      // In place up to the slot's end.
      if (size <= SLOT) {
        if (slot_used[s] < size) {
          slot_used[s] = (uint32_t)size;
        }
        return ptr;
      }
      void *moved = shiba_rt_alloc(size, align);
      if (moved != NULL) {
        memcpy(moved, ptr, slot_used[s]);
        slot_free(ptr, s);
      }
      return moved;
    }
    size_t used = 0;
    size_t len = huge_len(ptr, size, &used);
    if (len != 0) {
      if (size <= len && size > SLOT && COMMIT(ptr, size)) {
        return ptr;
      }
      void *moved = size > len ? huge_grow(ptr, size, used, len) : NULL;
      if (moved != NULL) {
        return moved;
      }
      moved = shiba_rt_alloc(size, align);
      if (moved != NULL) {
        memcpy(moved, ptr, used < size ? used : size);
        huge_free(ptr, len);
      }
      return moved;
    }
    // A malloc block growing into a slot or a huge block.
    if (size >= LARGE_MIN && size > old_size && (pthread_once(&slot_once, slot_init), slot_span != 0)) {
      void *block = shiba_rt_alloc(size, align);
      if (block != NULL) {
        size_t have = large_size(ptr);
        memcpy(block, ptr, have < size ? have : size);
        free(ptr);
      }
      return block;
    }
#endif
#ifdef __APPLE__
    // macOS's `realloc` of a large block keeps the pages of the one it left:
    // a 17 MiB vector grown by `push` and replaced 40 times held 687 MiB,
    // and 57 MiB when it is copied instead, in the same time.
    if (size >= ((size_t)1 << 20)) {
      void *moved = malloc(size);
      if (moved != NULL) {
        size_t have = malloc_size(ptr);
        memcpy(moved, ptr, have < size ? have : size);
        free(ptr);
      }
      return moved;
    }
#endif
    return realloc(ptr, size == 0 ? 1 : size);
  }
  void *fresh = shiba_rt_alloc(size, align);
  if (fresh == NULL) {
    return NULL;
  }
  if (ptr != NULL) {
    memcpy(fresh, ptr, old_size < size ? old_size : size);
    shiba_rt_free(ptr);
  }
  return fresh;
}

/// `size` zeroed bytes aligned to `align`, or NULL when the allocator
/// cannot. `calloc` hands out fresh pages without writing them.
void *shiba_rt_alloc_zeroed(size_t size, size_t align) {
  if (align <= 16 && (align & (align - 1)) == 0) {
#ifdef SHIBA_LARGE
    if (size > SLOT) {
      void *block = huge_alloc(size, 1);
      if (block != NULL) {
        return block;
      }
    }
#endif
    if (__builtin_expect(shiba_rt_heap_added != NULL, 0)) {
      return counted(calloc(size == 0 ? 1 : size, 1), size);
    }
    return calloc(size == 0 ? 1 : size, 1);
  }
  void *ptr = shiba_rt_alloc(size, align);
  if (ptr != NULL) {
    memset(ptr, 0, size);
  }
  return ptr;
}

/// Release a block `shiba_rt_alloc` returned.
void shiba_rt_free(void *ptr) {
#ifdef _WIN32
  // Over-aligned blocks come from `_aligned_malloc`, which `free` cannot take;
  // the check costs one load while there are none.
  if (__atomic_load_n(&shiba_win_aligned_live, __ATOMIC_RELAXED) != 0) {
    // Before the call: another thread may get the address at once.
    if (shiba_rt_heap_removed != NULL) {
      shiba_rt_heap_removed(ptr);
    }
    if (shiba_win_aligned_free(ptr)) {
      return;
    }
  }
#endif
#ifndef SHIBA_NO_SMALL
  size_t c = small_class(ptr);
  if (c < SMALL_CLASSES) {
    small_free(ptr, c);
    return;
  }
#endif
#ifdef SHIBA_LARGE
  size_t s = slot_of(ptr);
  if (s < SLOT_COUNT) {
    slot_free(ptr, s);
    return;
  }
  size_t used = 0;
  size_t len = huge_len(ptr, 0, &used);
  if (len != 0) {
    huge_free(ptr, len);
    return;
  }
#endif
  if (__builtin_expect(shiba_rt_heap_removed != NULL, 0)) {
    uncounted_free(ptr);
    return;
  }
  free(ptr);
}

/// Remember the process arguments `main` was handed.
void shiba_rt_set_args(int argc, char **argv) {
  shiba_argc = argc;
  shiba_argv = argv;
}

/// The process id of the running program.
/// WASI has no process ids (wasi-libc's `getpid` needs
/// `-lwasi-emulated-getpid`), so it is a constant there.
#ifdef __wasi__
int shiba_rt_pid(void) { return 1; }
#else
int shiba_rt_pid(void) { return (int)getpid(); }
#endif

/// Run `program` with `count` arguments (`arguments[i]` are NUL-terminated),
/// wait for it and return its exit status; a signal death is 128 + signal.
/// Returns -1 when it could not be started.
int shiba_rt_run(const char *program, const char *const *arguments,
                 size_t count) {
#ifdef __wasi__
  (void)program;
  (void)arguments;
  (void)count;
  static const char unsupported[] =
      "process spawning is not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#elif defined(_WIN32)
  // A Windows exit code has no signal part; it is returned as it is.
  int32_t out[4];
  fflush(stdout); // not all: a thread may be reading one
  if (shiba_win_spawn(program, arguments, count, NULL, 0, 0, NULL, 0, 0, 0, -1, 0, 0, out) != 0) {
    return -1;
  }
  int32_t status[3];
  int code;
  SHIBA_BLOCKING(code = shiba_win_wait(out[0], 0, status));
  return code == 1 ? status[0] : -1;
#else
  if (count > SIZE_MAX / sizeof(char *) - 2) {
    return -1;
  }
  char **argv = malloc((count + 2) * sizeof(char *));
  if (argv == NULL) {
    return -1;
  }
  argv[0] = (char *)program;
  for (size_t i = 0; i < count; i++) {
    argv[i + 1] = (char *)arguments[i];
  }
  argv[count + 1] = NULL;
  fflush(stdout);
  pid_t child;
  int rc = posix_spawnp(&child, program, NULL, NULL, argv, environ);
  free(argv);
  if (rc != 0) {
    return -1;
  }
  int status = 0;
  int waited;
  SHIBA_BLOCKING(while ((waited = (int)waitpid(child, &status, 0)) < 0 &&
                        errno == EINTR) {});
  if (waited < 0) {
    return -1;
  }
  if (WIFEXITED(status)) {
    return WEXITSTATUS(status);
  }
  if (WIFSIGNALED(status)) {
    return 128 + WTERMSIG(status);
  }
  return -1;
#endif
}

// ---- signals ----------------------------------------------------------------

#if !defined(__wasi__) && !defined(_WIN32)
/// The write end of the self-pipe: a handler writes one byte per signal.
static int shiba_signal_pipe[2] = {-1, -1};
static pthread_mutex_t shiba_signal_lock = PTHREAD_MUTEX_INITIALIZER;

/// The handler: one byte, so the reader learns which signal arrived.
static void shiba_signal_write(int sig) {
  int saved = errno;
  unsigned char byte = (unsigned char)sig;
  ssize_t ignored = write(shiba_signal_pipe[1], &byte, 1);
  (void)ignored;
  errno = saved;
}
#endif

/// The platform's number for the `which`th `std::signal::Signal` (0 interrupt,
/// 1 terminate, 2 hangup, 3 user 1, 4 user 2, 5 child), or -1.
int shiba_rt_signal_number(int which) {
#ifdef __wasi__
  (void)which;
  return -1;
#elif defined(_WIN32)
  // Console control events (win/sys.c): Ctrl-C, Ctrl-Break as the shutdown
  // request, a closed console as a hangup (or the shutdown request when no
  // hangup is caught), and a polled window size as SIGWINCH. The others have
  // no Windows equivalent.
  switch (which) {
  case 0:
    return SIGINT;
  case 1:
    return SIGTERM;
  case 2:
    return SIGHUP;
  case 6:
    return SIGWINCH;
  default:
    return -1;
  }
#else
  switch (which) {
  case 0:
    return SIGINT;
  case 1:
    return SIGTERM;
  case 2:
    return SIGHUP;
  case 3:
    return SIGUSR1;
  case 4:
    return SIGUSR2;
  case 5:
    return SIGCHLD;
  case 6:
    return SIGWINCH;
  case 7:
    return SIGCONT;
  default:
    return -1;
  }
#endif
}

/// The index of the signal `number` names, or -1.
static int shiba_signal_index(int number) {
#ifdef __wasi__
  (void)number;
  return -1;
#else
  for (int which = 0; which <= 7; which++) {
    if (shiba_rt_signal_number(which) == number) {
      return which;
    }
  }
  return -1;
#endif
}

/// Catch signal `sig` (a platform number): its handler writes to the
/// self-pipe. Returns 0, or `-errno`.
int shiba_rt_signal_catch(int sig) {
#ifdef __wasi__
  (void)sig;
  static const char unsupported[] = "signals are not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#elif defined(_WIN32)
  return shiba_win_signal_catch(shiba_signal_index(sig));
#else
  pthread_mutex_lock(&shiba_signal_lock);
  if (shiba_signal_pipe[0] < 0) {
    shiba_rt_fd_lock();
    if (pipe(shiba_signal_pipe) != 0) {
      int code = errno;
      shiba_rt_fd_unlock();
      pthread_mutex_unlock(&shiba_signal_lock);
      return -code;
    }
    fcntl(shiba_signal_pipe[0], F_SETFD, FD_CLOEXEC);
    fcntl(shiba_signal_pipe[1], F_SETFD, FD_CLOEXEC);
    shiba_rt_fd_unlock();
    fcntl(shiba_signal_pipe[0], F_SETFL, O_NONBLOCK);
    fcntl(shiba_signal_pipe[1], F_SETFL, O_NONBLOCK);
  }
  pthread_mutex_unlock(&shiba_signal_lock);
  struct sigaction action;
  memset(&action, 0, sizeof action);
  action.sa_handler = shiba_signal_write;
  sigemptyset(&action.sa_mask);
  action.sa_flags = SA_RESTART;
  return sigaction(sig, &action, NULL) == 0 ? 0 : -errno;
#endif
}

/// Give signal `sig` its default disposition again. Returns 0, or `-errno`.
int shiba_rt_signal_reset(int sig) {
#ifdef __wasi__
  (void)sig;
  static const char unsupported[] = "signals are not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#elif defined(_WIN32)
  return shiba_win_signal_reset(shiba_signal_index(sig));
#else
  struct sigaction action;
  memset(&action, 0, sizeof action);
  action.sa_handler = SIG_DFL;
  sigemptyset(&action.sa_mask);
  return sigaction(sig, &action, NULL) == 0 ? 0 : -errno;
#endif
}

/// Wait up to `timeout_ms` (-1 forever) for a caught signal: its index, or -1
/// when none arrived.
int shiba_rt_signal_next(int timeout_ms) {
#ifdef __wasi__
  (void)timeout_ms;
  static const char unsupported[] = "signals are not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#elif defined(_WIN32)
  int index;
  SHIBA_BLOCKING(index = shiba_win_signal_next(timeout_ms));
  return index;
#else
  if (shiba_signal_pipe[0] < 0) {
    return -1;
  }
  struct pollfd waiting;
  waiting.fd = shiba_signal_pipe[0];
  waiting.events = POLLIN;
  waiting.revents = 0;
  int rc;
  SHIBA_BLOCKING(do {
    rc = poll(&waiting, 1, timeout_ms);
  } while (rc < 0 && errno == EINTR));
  if (rc <= 0) {
    return -1;
  }
  unsigned char byte = 0;
  if (read(shiba_signal_pipe[0], &byte, 1) != 1) {
    return -1;
  }
  return shiba_signal_index((int)byte);
#endif
}

// ---- processes --------------------------------------------------------------

// These read `environ`; Windows builds its environment in win/proc.c.
#ifndef _WIN32
/// The name part of a `NAME=VALUE` entry, and its length.
static size_t shiba_env_name(const char *entry) {
  const char *equals = strchr(entry, '=');
  return equals == NULL ? strlen(entry) : (size_t)(equals - entry);
}

/// Whether `entry`'s name is one of `env`'s, so the caller's copy is stale.
static int shiba_env_replaced(const char *const *env, size_t envc,
                              const char *entry) {
  size_t length = shiba_env_name(entry);
  for (size_t i = 0; i < envc; i++) {
    if (shiba_env_name(env[i]) == length && memcmp(env[i], entry, length) == 0) {
      return 1;
    }
  }
  return 0;
}

/// The environment `posix_spawnp` gets: the process's own entries (none when
/// `clear`), minus the names `env` overrides or removes, plus every `env`
/// entry that has a value. An entry with no `=` is a removal.
static char **shiba_build_env(const char *const *env, size_t envc, int clear) {
  // One block: the pointer list, then copies of the process's entries (taken
  // under the env lock, so a later `setenv` can't pull them from under the
  // child's `exec`). One `free` releases it.
  size_t base = 0;
  size_t chars = 0;
  pthread_rwlock_rdlock(&shiba_env_lock);
  if (!clear) {
    for (; environ[base] != NULL; base++) {
      chars += strlen(environ[base]) + 1;
    }
  }
  char **list = malloc((base + envc + 1) * sizeof(char *) + chars);
  if (list == NULL) {
    pthread_rwlock_unlock(&shiba_env_lock);
    return NULL;
  }
  char *pool = (char *)(list + base + envc + 1);
  size_t count = 0;
  for (size_t i = 0; i < base; i++) {
    if (shiba_env_replaced(env, envc, environ[i])) {
      continue;
    }
    size_t len = strlen(environ[i]) + 1;
    memcpy(pool, environ[i], len);
    list[count++] = pool;
    pool += len;
  }
  pthread_rwlock_unlock(&shiba_env_lock);
  for (size_t i = 0; i < envc; i++) {
    if (strchr(env[i], '=') == NULL) {
      continue;
    }
    list[count++] = (char *)env[i];
  }
  list[count] = NULL;
  return list;
}
#endif

#if !defined(__wasi__) && !defined(_WIN32)
#if defined(__linux__)
int pipe2(int fds[2], int flags);
#endif

/// Move `*fd` above 0/1/2 so no `dup2` onto those clobbers it. Keeps
/// FD_CLOEXEC. Returns 0, or `-errno`.
static int shiba_fd_above_std(int *fd) {
  if (*fd > 2) {
    return 0;
  }
  int moved = fcntl(*fd, F_DUPFD_CLOEXEC, 3);
  if (moved < 0) {
    return -errno;
  }
  close(*fd);
  *fd = moved;
  return 0;
}

/// A pipe with FD_CLOEXEC on both ends, both above fd 2, so a child spawned
/// at the same time on another thread inherits neither. Returns 0, or
/// `-errno`; on error `fds` stays {-1, -1}.
static int shiba_pipe(int fds[2]) {
#if defined(__linux__)
  if (pipe2(fds, O_CLOEXEC) != 0) {
    fds[0] = fds[1] = -1;
    return -errno;
  }
#else
  // No `pipe2`: the fork lock keeps a spawn out of the `pipe`/`fcntl` gap.
  shiba_rt_fd_lock();
  if (pipe(fds) != 0) {
    shiba_rt_fd_unlock();
    fds[0] = fds[1] = -1;
    return -errno;
  }
  if (fcntl(fds[0], F_SETFD, FD_CLOEXEC) != 0 || fcntl(fds[1], F_SETFD, FD_CLOEXEC) != 0) {
    int code = -errno;
    shiba_rt_fd_unlock();
    close(fds[0]);
    close(fds[1]);
    fds[0] = fds[1] = -1;
    return code;
  }
  shiba_rt_fd_unlock();
#endif
  int code = shiba_fd_above_std(&fds[0]);
  if (code == 0) {
    code = shiba_fd_above_std(&fds[1]);
  }
  if (code != 0) {
    close(fds[0]);
    close(fds[1]);
    fds[0] = fds[1] = -1;
  }
  return code;
}

#if defined(SHIBA_RT_SPAWN_FORK) ||                                                \
    !(defined(__APPLE__) || defined(__GLIBC__))
#define SHIBA_SPAWN_FORK 1
#endif
#include <sys/resource.h>
#if defined(__linux__)
#if defined(__has_include)
#if __has_include(<linux/close_range.h>)
#include <linux/close_range.h>
#endif
#endif
#include <sys/prctl.h>
#include <sys/syscall.h>
#endif
/// shibalang's `Rlimit` codes to the platform's; -1 for none.
static int shiba_rlimit_resource(int64_t code) {
  switch (code) {
  case 0: return RLIMIT_CPU;
  case 1: return RLIMIT_FSIZE;
  case 2: return RLIMIT_DATA;
  case 3: return RLIMIT_STACK;
  case 4: return RLIMIT_CORE;
  case 5: return RLIMIT_AS;
  case 6: return RLIMIT_NOFILE;
  case 7: return RLIMIT_NPROC;
  default: return -1;
  }
}
/// Open descriptors >= 3 other than `skip0`/`skip1`, listed from
/// `/proc/self/fd` or `/dev/fd` into a malloc'd array. Call before `fork`.
/// A listing is trusted only if it shows its own directory descriptor and a
/// sentinel descriptor opened just before (a stub `/dev/fd` that lists only
/// 0-2, or a chroot's empty `/proc`, fails that). NULL with `*count` -1 when
/// there is no trustworthy listing; the caller then sweeps by number.
static int *shiba_list_fds(int skip0, int skip1, long *count) {
  *count = -1;
  int sentinel = open("/dev/null", O_RDONLY | O_CLOEXEC);
  if (sentinel < 0) {
    return NULL;
  }
  int high = fcntl(sentinel, F_DUPFD_CLOEXEC, 3);
  close(sentinel);
  if (high < 0) {
    return NULL;
  }
  sentinel = high;
  static const char *const roots[] = {"/proc/self/fd", "/dev/fd"};
  int *list = NULL;
  for (int r = 0; r < 2 && list == NULL; r++) {
    DIR *dir = opendir(roots[r]);
    if (dir == NULL) {
      continue;
    }
    size_t cap = 64;
    size_t len = 0;
    int saw_dir = 0;
    int saw_sentinel = 0;
    int *found = malloc(cap * sizeof(int));
    struct dirent *entry;
    while (found != NULL && (entry = readdir(dir)) != NULL) {
      char *end;
      long fd = strtol(entry->d_name, &end, 10);
      if (*end != 0 || end == entry->d_name) {
        continue;
      }
      if (fd == dirfd(dir)) {
        saw_dir = 1;
        continue;
      }
      if (fd == sentinel) {
        saw_sentinel = 1;
      }
      if (fd < 3 || fd == skip0 || fd == skip1) {
        continue;
      }
      if (len == cap) {
        int *bigger = realloc(found, cap * 2 * sizeof(int));
        if (bigger == NULL) {
          free(found);
          found = NULL;
          break;
        }
        found = bigger;
        cap *= 2;
      }
      found[len++] = (int)fd;
    }
    closedir(dir);
    if (found != NULL && saw_dir && saw_sentinel) {
      list = found;
      *count = (long)len;
    } else {
      free(found);
    }
  }
  close(sentinel);
  return list;
}

/// Mark every descriptor from 3 up close-on-exec: `close_range` where the
/// kernel has it (Linux 5.11, FreeBSD 14; probed at run time), else exactly
/// the `count` listed ones, else (no trustworthy listing) every number below
/// `limit`. `full` skips the first two (test hook). Async-signal-safe.
static void shiba_child_cloexec_all(const int *list, long count, long limit, int full) {
#if defined(CLOSE_RANGE_CLOEXEC) && (defined(__linux__) || defined(__FreeBSD__))
  if (!full) {
#if defined(__linux__) && defined(SYS_close_range)
    if (syscall(SYS_close_range, 3U, ~0U, CLOSE_RANGE_CLOEXEC) == 0) {
      return;
    }
#else
    if (close_range(3U, ~0U, CLOSE_RANGE_CLOEXEC) == 0) {
      return;
    }
#endif
  }
#endif
  if (count >= 0 && !full) {
    for (long i = 0; i < count; i++) {
      int flags = fcntl(list[i], F_GETFD);
      if (flags >= 0 && (flags & FD_CLOEXEC) == 0) {
        fcntl(list[i], F_SETFD, flags | FD_CLOEXEC);
      }
    }
    return;
  }
  for (long fd = 3; fd < limit; fd++) {
    int flags = fcntl((int)fd, F_GETFD);
    if (flags >= 0 && (flags & FD_CLOEXEC) == 0) {
      fcntl((int)fd, F_SETFD, flags | FD_CLOEXEC);
    }
  }
}

/// As `posix_spawn` with `SETSIGDEF`/`SETSIGMASK` (and Rust's `Command`):
/// SIGPIPE default, every caught handler default (an exec would anyway; this
/// closes the window before it), signal mask empty. Async-signal-safe.
static void shiba_child_signals(void) {
  struct sigaction action;
  for (int sig = 1; sig < NSIG; sig++) {
    if (sig == SIGKILL || sig == SIGSTOP) {
      continue;
    }
    int caught = sigaction(sig, NULL, &action) == 0 &&
                 action.sa_handler != SIG_DFL && action.sa_handler != SIG_IGN;
    if (sig == SIGPIPE || caught) {
      memset(&action, 0, sizeof action);
      action.sa_handler = SIG_DFL;
      sigaction(sig, &action, NULL);
    }
  }
  sigset_t none;
  sigemptyset(&none);
  pthread_sigmask(SIG_SETMASK, &none, NULL);
}

/// Point `fd` at `/dev/null`. Async-signal-safe.
static int shiba_child_null(int fd, int flags) {
  int null = open("/dev/null", flags);
  if (null < 0) {
    return -1;
  }
  if (null != fd) {
    if (dup2(null, fd) < 0) {
      return -1;
    }
    close(null);
  }
  return 0;
}

/* ---- landlock, uid/gid, rlimit_soft ---- */

/// The process's real user id.
int32_t shiba_rt_uid(void) {
#ifdef __wasi__
  static const char unsupported[] = "uid is not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#else
  return (int32_t)getuid();
#endif
}

/// The process's real group id.
int32_t shiba_rt_gid(void) {
#ifdef __wasi__
  static const char unsupported[] = "gid is not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#else
  return (int32_t)getgid();
#endif
}

#if defined(__linux__) && !defined(__wasi__)
/// Landlock, as the kernel's `linux/landlock.h` defines it: three syscalls,
/// 444-446 on every architecture, and the access bits below.
#if !defined(SYS_landlock_create_ruleset)
#define SYS_landlock_create_ruleset 444
#endif
#if !defined(SYS_landlock_add_rule)
#define SYS_landlock_add_rule 445
#endif
#if !defined(SYS_landlock_restrict_self)
#define SYS_landlock_restrict_self 446
#endif

#define SHIBA_LL_CREATE_RULESET_VERSION 1
#define SHIBA_LL_RULE_PATH_BENEATH 1

#define SHIBA_LL_FS_EXECUTE 0x0001u
#define SHIBA_LL_FS_WRITE_FILE 0x0002u
#define SHIBA_LL_FS_READ_FILE 0x0004u
#define SHIBA_LL_FS_READ_DIR 0x0008u
#define SHIBA_LL_FS_REMOVE_DIR 0x0010u
#define SHIBA_LL_FS_REMOVE_FILE 0x0020u
#define SHIBA_LL_FS_MAKE_CHAR 0x0040u
#define SHIBA_LL_FS_MAKE_DIR 0x0080u
#define SHIBA_LL_FS_MAKE_REG 0x0100u
#define SHIBA_LL_FS_MAKE_SOCK 0x0200u
#define SHIBA_LL_FS_MAKE_FIFO 0x0400u
#define SHIBA_LL_FS_MAKE_BLOCK 0x0800u
#define SHIBA_LL_FS_MAKE_SYM 0x1000u
#define SHIBA_LL_FS_REFER 0x2000u
#define SHIBA_LL_FS_TRUNCATE 0x4000u
#define SHIBA_LL_FS_IOCTL_DEV 0x8000u
#define SHIBA_LL_FS_RESOLVE_UNIX 0x10000u
#define SHIBA_LL_NET_BIND_TCP 0x1u
#define SHIBA_LL_NET_CONNECT_TCP 0x2u

/// The rights a file can be given (`fs.rs:213-215`); the directory ones are
/// a kernel `EINVAL` on a regular file.
#define SHIBA_LL_FS_FILE                                                       \
  (SHIBA_LL_FS_EXECUTE | SHIBA_LL_FS_WRITE_FILE | SHIBA_LL_FS_READ_FILE |      \
   SHIBA_LL_FS_TRUNCATE | SHIBA_LL_FS_IOCTL_DEV | SHIBA_LL_FS_RESOLVE_UNIX)

/// The rights read-only access needs, every ABI (`fs.rs:114-131`).
#define SHIBA_LL_FS_READ                                                       \
  (SHIBA_LL_FS_EXECUTE | SHIBA_LL_FS_READ_FILE | SHIBA_LL_FS_READ_DIR)

/// The rights write access needs at `abi` (`fs.rs:138-157`).
static uint64_t shiba_landlock_fs_write(uint64_t abi) {
  uint64_t bits = SHIBA_LL_FS_WRITE_FILE | SHIBA_LL_FS_REMOVE_DIR |
                  SHIBA_LL_FS_REMOVE_FILE | SHIBA_LL_FS_MAKE_CHAR |
                  SHIBA_LL_FS_MAKE_DIR | SHIBA_LL_FS_MAKE_REG |
                  SHIBA_LL_FS_MAKE_SOCK | SHIBA_LL_FS_MAKE_FIFO |
                  SHIBA_LL_FS_MAKE_BLOCK | SHIBA_LL_FS_MAKE_SYM;
  if (abi >= 2) {
    bits |= SHIBA_LL_FS_REFER;
  }
  if (abi >= 3) {
    bits |= SHIBA_LL_FS_TRUNCATE;
  }
  if (abi >= 5) {
    bits |= SHIBA_LL_FS_IOCTL_DEV;
  }
  if (abi >= 9) {
    bits |= SHIBA_LL_FS_RESOLVE_UNIX;
  }
  return bits;
}

/// The kernel's `struct landlock_ruleset_attr`, as far as ABI 9 goes: `scoped`
/// (ABI 6) is never set, so the call passes 8 or 16 of these 16 bytes.
struct shiba_landlock_ruleset_attr {
  uint64_t handled_access_fs;
  uint64_t handled_access_net;
};

/// `struct landlock_path_beneath_attr`.
struct shiba_landlock_path_beneath_attr {
  uint64_t allowed_access;
  int32_t parent_fd;
} __attribute__((packed));

_Static_assert(sizeof(struct shiba_landlock_ruleset_attr) == 16,
               "landlock ruleset attr is two 64-bit words");
_Static_assert(sizeof(struct shiba_landlock_path_beneath_attr) == 12,
               "landlock path attr is 8 bytes and an int");

/// The Landlock ABI the running kernel implements; 0 when it has none
/// (no Landlock, or the LSM is not enabled).
int32_t shiba_rt_landlock_abi(void) {
  long version = syscall(SYS_landlock_create_ruleset, NULL, 0,
                         SHIBA_LL_CREATE_RULESET_VERSION);
  if (version < 1 || version > 0x7fffffffL) {
    return 0;
  }
  return (int32_t)version;
}

/// A ruleset handling every filesystem right `abi` knows and, with
/// `net`, every network right. Nothing is allowed by it yet. `*out` receives
/// the descriptor, which the kernel opens close-on-exec. Returns 0, or
/// `-errno` (`-ENOTSUP` for a network ruleset below ABI 4).
int32_t shiba_rt_landlock_new(int64_t abi, int32_t net, int32_t *out) {
  struct shiba_landlock_ruleset_attr attr;
  size_t size = sizeof(attr.handled_access_fs);
  if (abi < 1) {
    return -ENOTSUP;
  }
  if (abi > 9) {
    // ABI 10 and 11 add no filesystem right; of a newer kernel, handle what
    // ABI 9 names and leave the rest open.
    abi = 9;
  }
  memset(&attr, 0, sizeof attr);
  attr.handled_access_fs = shiba_landlock_fs_write((uint64_t)abi) |
                           SHIBA_LL_FS_READ;
  if (net) {
    if (abi < 4) {
      return -ENOTSUP;
    }
    attr.handled_access_net = SHIBA_LL_NET_BIND_TCP | SHIBA_LL_NET_CONNECT_TCP;
    size = sizeof attr;
  }
  long fd = syscall(SYS_landlock_create_ruleset, &attr, size, 0);
  if (fd < 0) {
    return -(int32_t)errno;
  }
  if (fd > INT32_MAX) {
    close((int)fd);
    return -EMFILE;
  }
  // As a pipe: never on 0-2, where the child's own `dup2` would clobber it and
  // `restrict_self` would then close one of the standard streams.
  int ruleset = (int)fd;
  int moved = shiba_fd_above_std(&ruleset);
  if (moved != 0) {
    close((int)fd);
    return moved;
  }
  *out = ruleset;
  return 0;
}

/// Let `path` — one file, or a directory and everything under it — have
/// the read and execute rights, or with `write` the write rights, that `abi`
/// defines. Returns 0, or `-errno`.
int32_t shiba_rt_landlock_allow(int32_t ruleset, const char *path, int64_t abi,
                                int32_t write) {
  struct shiba_landlock_path_beneath_attr rule;
  struct stat info;
  int saved;
  if (abi < 1) {
    return -ENOTSUP;
  }
  if (abi > 9) {
    abi = 9;
  }
  // `O_PATH`: the rule takes the descriptor itself, not a readable file.
  int parent = open(path, O_PATH | O_CLOEXEC);
  if (parent < 0) {
    return -(int32_t)errno;
  }
  if (fstat(parent, &info) != 0) {
    saved = errno;
    close(parent);
    return -saved;
  }
  uint64_t access = write ? shiba_landlock_fs_write((uint64_t)abi)
                          : SHIBA_LL_FS_READ;
  if (!S_ISDIR(info.st_mode)) {
    access &= SHIBA_LL_FS_FILE;
  }
  rule.allowed_access = access;
  rule.parent_fd = parent;
  long rc = syscall(SYS_landlock_add_rule, ruleset, SHIBA_LL_RULE_PATH_BENEATH,
                    &rule, 0);
  saved = errno;
  close(parent);
  if (rc < 0) {
    return -saved;
  }
  return 0;
}

/// Put the child under `ruleset` before `exec` — no new privileges, then
/// one `restrict_self` syscall. Async-signal-safe (`prctl`, `syscall`,
/// `close`); the descriptor is closed on every path. Returns 0, or `-errno`.
static int shiba_child_landlock(int ruleset) {
  int saved = 0;
  if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0) {
    saved = errno;
  } else if (syscall(SYS_landlock_restrict_self, ruleset, 0) < 0) {
    saved = errno;
  }
  close(ruleset);
  return saved == 0 ? 0 : -saved;
}
#else
int32_t shiba_rt_landlock_abi(void) { return 0; }

int32_t shiba_rt_landlock_new(int64_t abi, int32_t net, int32_t *out) {
  (void)abi;
  (void)net;
  (void)out;
  return -ENOTSUP;
}

int32_t shiba_rt_landlock_allow(int32_t ruleset, const char *path, int64_t abi,
                                int32_t write) {
  (void)ruleset;
  (void)path;
  (void)abi;
  (void)write;
  return -ENOTSUP;
}

/// Never reached: `shiba_rt_spawn` refuses a ruleset before it forks here.
static int shiba_child_landlock(int ruleset) {
  (void)ruleset;
  return -ENOTSUP;
}
#endif

/* ---- end ---- */

/// The by-number sweep's bound (only when no trustworthy listing and no
/// `close_range`): the larger of the hard and soft limits, at least 65536 so
/// a limit lowered after descriptors were opened still sweeps them, at most
/// 2^20. A descriptor above that, with no listing, can leak.
static long shiba_fd_sweep_limit(void) {
  long limit = 65536;
  struct rlimit nofile;
  if (getrlimit(RLIMIT_NOFILE, &nofile) == 0) {
    rlim_t top = nofile.rlim_max > nofile.rlim_cur ? nofile.rlim_max : nofile.rlim_cur;
    if (top != RLIM_INFINITY && (long)top > limit) {
      limit = (long)top;
    }
  }
  if (limit > (1L << 20)) {
    limit = 1L << 20;
  }
  return limit;
}

/// Test hook: SHIBA_FD_SWEEP=full forces the by-number sweep.
static int shiba_fd_sweep_full(void) {
  pthread_rwlock_rdlock(&shiba_env_lock);
  const char *hook = getenv("SHIBA_FD_SWEEP");
  int full = hook != NULL && strcmp(hook, "full") == 0;
  pthread_rwlock_unlock(&shiba_env_lock);
  return full;
}

/// `execve` `program`, searching `path` (`NULL`: `program` has a `/`) when it
/// has none. Returns the `errno` of the failure: it never comes back on
/// success. Async-signal-safe.
static int shiba_exec_search(const char *program, char **argv, char **envp,
                             const char *path, size_t program_len) {
  if (path == NULL) {
    execve(program, argv, envp);
    return errno;
  }
  char full[PATH_MAX];
  int seen_access = 0;
  const char *at = path;
  for (;;) {
    const char *end = at;
    while (*end != 0 && *end != ':') {
      end++;
    }
    size_t dir_len = (size_t)(end - at);
    if (dir_len == 0) {
      dir_len = 1;
      at = ".";
    }
    if (dir_len + 1 + program_len < sizeof full) {
      memcpy(full, at, dir_len);
      full[dir_len] = '/';
      memcpy(full + dir_len + 1, program, program_len + 1);
      execve(full, argv, envp);
      if (errno == EACCES) {
        seen_access = 1;
      } else if (errno != ENOENT && errno != ENOTDIR) {
        return errno;
      }
    }
    if (*end == 0) {
      break;
    }
    at = end + 1;
  }
  return seen_access ? EACCES : ENOENT;
}

/// `pre`'s umask, parent-death signal and resource limits (layout:
/// `[setsid, umask, pdeathsig, landlock, (resource, soft, hard)...]`; hard -2
/// = soft only), applied in the child before `exec`; `parent` is the
/// forking process's pid. Returns 0, `-1` when the parent already died (the
/// caller `_exit`s), or a positive `errno`. Async-signal-safe.
static int shiba_child_pre(const int64_t *pre, size_t pre_len, pid_t parent) {
  if (pre_len < 4) {
    return 0;
  }
  if (pre[1] >= 0) {
    umask((mode_t)pre[1]);
  }
#if defined(__linux__)
  if (pre[2] != 0) {
    if (prctl(PR_SET_PDEATHSIG, (unsigned long)pre[2]) != 0) {
      return errno;
    }
    // The parent may have died before the call.
    if (getppid() != parent) {
      return -1;
    }
  }
#else
  (void)parent;
#endif
  for (size_t i = 4; i + 3 <= pre_len; i += 3) {
    int resource = shiba_rlimit_resource(pre[i]);
    struct rlimit limit;
    if (pre[i + 2] == -2) {
      // Only the soft limit, clamped to the hard one it inherits.
      if (getrlimit(resource, &limit) != 0) {
        return errno;
      }
      rlim_t soft = pre[i + 1] < 0 ? RLIM_INFINITY : (rlim_t)pre[i + 1];
      limit.rlim_cur = soft < limit.rlim_max ? soft : limit.rlim_max;
    } else {
      limit.rlim_cur = pre[i + 1] < 0 ? RLIM_INFINITY : (rlim_t)pre[i + 1];
      limit.rlim_max = pre[i + 2] < 0 ? RLIM_INFINITY : (rlim_t)pre[i + 2];
    }
    if (setrlimit(resource, &limit) != 0) {
      return errno;
    }
  }
  return 0;
}

/// `posix_spawnp` by hand, for a `cwd` the platform can't give it: fork,
/// set up the child with async-signal-safe calls only, then search `PATH`
/// with `execve`. An exec failure comes back through a CLOEXEC pipe.
/// `in_fd`/`out_fd`/`err_fd` are the child's pipe ends or -1. Returns 0, or
/// `-errno`.
static int shiba_spawn_fork(const char *program, char **argv, char **envp,
                            const char *cwd, int in_mode, int out_mode,
                            int err_mode, int in_fd, int out_fd, int err_fd,
                            int process_group, const int64_t *pre,
                            size_t pre_len, pid_t *child) {
  // `pre` is `[setsid, umask or -1, parent-death signal or 0,
  // landlock ruleset or -1, (resource, soft, hard)...]`, applied in the child
  // before `exec`. A triple whose `hard` is -2 lowers only the soft limit and
  // keeps the inherited hard one.
  pid_t parent = getpid();
  long fd_limit = shiba_fd_sweep_limit();
  int full_sweep = shiba_fd_sweep_full();
  // Everything that allocates or reads the environment happens here.
  char path_copy[16384];
  const char *path = NULL;
  if (strchr(program, '/') == NULL) {
    pthread_rwlock_rdlock(&shiba_env_lock);
    const char *found = getenv("PATH");
    snprintf(path_copy, sizeof path_copy, "%s", found != NULL ? found : "/usr/bin:/bin");
    pthread_rwlock_unlock(&shiba_env_lock);
    path = path_copy;
  }
  size_t program_len = strlen(program);
  int report[2];
  int code = shiba_pipe(report);
  if (code != 0) {
    return code;
  }
  // Under the fd lock: nothing is half-made at `fork`, and the listing
  // covers every descriptor the child will see. Signals blocked across the
  // fork so no handler runs in the child before `shiba_child_signals`.
  long listed = -1;
  shiba_rt_fd_lock();
  int *list = full_sweep ? NULL : shiba_list_fds(report[0], report[1], &listed);
  sigset_t all, saved;
  sigfillset(&all);
  pthread_sigmask(SIG_SETMASK, &all, &saved);
  pid_t pid = fork();
  if (pid != 0) {
    pthread_sigmask(SIG_SETMASK, &saved, NULL);
    shiba_rt_fd_unlock();
    free(list);
  }
  if (pid < 0) {
    code = -errno;
    close(report[0]);
    close(report[1]);
    return code;
  }
  if (pid == 0) {
    int err = 0;
    shiba_child_signals();
    // Security: as `POSIX_SPAWN_CLOEXEC_DEFAULT` does, no descriptor above
    // stderr survives `exec` unless dup2'd onto 0-2 below; the report pipe
    // is close-on-exec already. Before `setrlimit`, which may lower the
    // sweep's bound.
    shiba_child_cloexec_all(list, listed, fd_limit, full_sweep);
    int new_session = pre_len >= 4 && pre[0] != 0;
    if (new_session && setsid() < 0) {
      goto fail;
    }
    if (!new_session && process_group >= 0 &&
        setpgid(0, (pid_t)process_group) != 0) {
      goto fail;
    }
    int pre_err = shiba_child_pre(pre, pre_len, parent);
    if (pre_err < 0) {
      _exit(127);
    }
    if (pre_err > 0) {
      errno = pre_err;
      goto fail;
    }
    if ((in_mode == 1 && shiba_child_null(0, O_RDONLY) != 0) ||
        (in_mode == 2 && dup2(in_fd, 0) < 0) ||
        (out_mode == 1 && shiba_child_null(1, O_WRONLY) != 0) ||
        (out_mode == 2 && dup2(out_fd, 1) < 0) ||
        (err_mode == 3 && dup2(1, 2) < 0) ||
        (err_mode == 1 && shiba_child_null(2, O_WRONLY) != 0) ||
        (err_mode == 2 && dup2(err_fd, 2) < 0)) {
      goto fail;
    }
    // Last, after the standard streams (`/dev/null` needs a right the
    // ruleset may not give) and before `exec`, which needs EXECUTE on the
    // program.
    if (pre_len >= 4 && pre[3] >= 0) {
      int confined = shiba_child_landlock((int)pre[3]);
      if (confined != 0) {
        errno = -confined;
        goto fail;
      }
    }
    if (cwd != NULL && chdir(cwd) != 0) {
      goto fail;
    }
    errno = shiba_exec_search(program, argv, envp, path, program_len);
  fail:
    err = errno;
    while (write(report[1], &err, sizeof err) < 0 && errno == EINTR) {
    }
    _exit(127);
  }
  close(report[1]);
  int err = 0;
  ssize_t got;
  do {
    got = read(report[0], &err, sizeof err);
  } while (got < 0 && errno == EINTR);
  close(report[0]);
  if (got == (ssize_t)sizeof err) {
    while (waitpid(pid, NULL, 0) < 0 && errno == EINTR) {
    }
    return -err;
  }
  *child = pid;
  shiba_rt_vc_child((int32_t)pid);
  return 0;
}
#endif

#ifdef _WIN32
/// What the block above gives that needs no fork or spawn. There are no Unix
/// users (`getuid` is a fixed id) and no Landlock.
int32_t shiba_rt_uid(void) { return (int32_t)getuid(); }

int32_t shiba_rt_gid(void) { return (int32_t)getgid(); }

int32_t shiba_rt_landlock_abi(void) { return 0; }

int32_t shiba_rt_landlock_new(int64_t abi, int32_t net, int32_t *out) {
  (void)abi;
  (void)net;
  (void)out;
  return -ENOTSUP;
}

int32_t shiba_rt_landlock_allow(int32_t ruleset, const char *path, int64_t abi,
                                int32_t write) {
  (void)ruleset;
  (void)path;
  (void)abi;
  (void)write;
  return -ENOTSUP;
}
#endif

/// A pipe with FD_CLOEXEC on both ends, both above fd 2. Returns 0, or
/// `-errno`; on error `fds` stays {-1, -1}.
int shiba_rt_pipe(int *fds) {
#if defined(__wasi__)
  (void)fds;
  return -ENOTSUP;
#elif defined(_WIN32)
  // Never inherited (win/fd.c), which is what close-on-exec asks for.
  return pipe(fds) == 0 ? 0 : -errno;
#else
  return shiba_pipe(fds);
#endif
}

/* ---- pty ---- */
#if !defined(__wasi__) && (defined(__linux__) || defined(__APPLE__))
_Static_assert(sizeof(struct winsize) == 8, "struct winsize is four shorts");

/// A second descriptor for the terminal `fd`, close-on-exec, as `try_clone`
/// needs. Returns the descriptor, or `-errno`.
int shiba_rt_pty_dup(int fd) {
  int copy = fcntl(fd, F_DUPFD_CLOEXEC, 3);
  return copy < 0 ? -errno : copy;
}

/// The slave's name for the pty `master`, NUL-terminated in `out`. Linux:
/// `ptsname_r`. macOS has no `ptsname_r` here: `ptsname` fills a static
/// buffer, so it runs under the fd lock and is copied before the unlock.
/// Returns 0, or `-errno`.
static int shiba_pty_slave_name(int master, char *out, size_t cap) {
#if defined(__linux__)
  int rc = ptsname_r(master, out, cap);
  return rc == 0 ? 0 : -rc;
#else
  int code = 0;
  shiba_rt_fd_lock();
  const char *name = ptsname(master);
  size_t len = name == NULL ? 0 : strlen(name);
  if (name == NULL) {
    code = -errno;
  } else if (len + 1 > cap) {
    code = -ERANGE;
  } else {
    memcpy(out, name, len + 1);
  }
  shiba_rt_fd_unlock();
  return code;
#endif
}

/// Start `program` with `argc` arguments on a new pseudo-terminal of `rows` by
/// `cols`. The child is a session leader with the terminal as its controlling
/// terminal and 0/1/2 on it, so `pre[0]` (the session) is implied and a
/// `process_group` is not taken; `cwd`, `env` and `pre`'s umask, parent-death
/// signal and limits apply. `out` receives the pid and the parent's master
/// descriptor. Returns 0, or `-errno`.
int shiba_rt_spawn_pty(const char *program, const char *const *args, size_t argc,
                       const char *const *env, size_t envc, int env_clear,
                       const char *cwd, int rows, int cols,
                       const int64_t *pre, size_t pre_len, int32_t *out) {
  out[0] = -1;
  out[1] = -1;
#if !defined(__linux__)
  if (pre_len >= 4 && (pre[2] != 0 || pre[3] >= 0)) {
    return -ENOTSUP; // no parent-death signal or Landlock outside Linux
  }
#endif
  if (argc > SIZE_MAX / sizeof(char *) - 2) {
    return -E2BIG;
  }
  char **argv = malloc((argc + 2) * sizeof(char *));
  if (argv == NULL) {
    return -ENOMEM;
  }
  argv[0] = (char *)program;
  for (size_t i = 0; i < argc; i++) {
    argv[i + 1] = (char *)args[i];
  }
  argv[argc + 1] = NULL;
  char **envp = shiba_build_env(env, envc, env_clear);
  if (envp == NULL) {
    free(argv);
    return -ENOMEM;
  }
  int code = 0;
  int master = -1;
#if defined(__linux__)
  master = posix_openpt(O_RDWR | O_NOCTTY | O_CLOEXEC);
  code = master < 0 ? -errno : 0;
#else
  // No atomic form: the fork lock keeps a concurrent spawn out of the gap
  // between the open and close-on-exec.
  shiba_rt_fd_lock();
  master = posix_openpt(O_RDWR | O_NOCTTY);
  code = master < 0 ? -errno : 0;
  if (code == 0 && fcntl(master, F_SETFD, FD_CLOEXEC) != 0) {
    code = -errno;
  }
  shiba_rt_fd_unlock();
#endif
  if (code == 0) {
    code = shiba_fd_above_std(&master);
  }
  if (code == 0 && (grantpt(master) != 0 || unlockpt(master) != 0)) {
    code = -errno;
  }
  char slave[PATH_MAX];
  if (code == 0) {
    code = shiba_pty_slave_name(master, slave, sizeof slave);
  }
  if (code != 0) {
    if (master >= 0) {
      close(master);
    }
    free(envp);
    free(argv);
    return code;
  }
  // Everything that allocates or reads the environment happens here.
  char path_copy[16384];
  const char *path = NULL;
  if (strchr(program, '/') == NULL) {
    pthread_rwlock_rdlock(&shiba_env_lock);
    const char *found = getenv("PATH");
    snprintf(path_copy, sizeof path_copy, "%s", found != NULL ? found : "/usr/bin:/bin");
    pthread_rwlock_unlock(&shiba_env_lock);
    path = path_copy;
  }
  size_t program_len = strlen(program);
  int report[2];
  code = shiba_pipe(report);
  if (code != 0) {
    close(master);
    free(envp);
    free(argv);
    return code;
  }
  pid_t parent = getpid();
  long fd_limit = shiba_fd_sweep_limit();
  int full_sweep = shiba_fd_sweep_full();
  // Under the fd lock, as `shiba_spawn_fork`: nothing is half-made at `fork`
  // and signals are blocked so no handler runs in the child first.
  long listed = -1;
  shiba_rt_fd_lock();
  int *list = full_sweep ? NULL : shiba_list_fds(report[0], report[1], &listed);
  sigset_t all, saved;
  sigfillset(&all);
  pthread_sigmask(SIG_SETMASK, &all, &saved);
  pid_t pid = fork();
  if (pid != 0) {
    pthread_sigmask(SIG_SETMASK, &saved, NULL);
    shiba_rt_fd_unlock();
    free(list);
  }
  if (pid < 0) {
    code = -errno;
    close(report[0]);
    close(report[1]);
    close(master);
    free(envp);
    free(argv);
    return code;
  }
  if (pid == 0) {
    int err = 0;
    shiba_child_signals();
    // A new terminal must answer ^C and hangups even when this process was
    // started with them ignored, which `exec` would pass on.
    static const int keys[] = {SIGHUP,  SIGINT,  SIGQUIT, SIGTERM, SIGALRM,
                               SIGCHLD, SIGTSTP, SIGTTIN, SIGTTOU};
    for (size_t i = 0; i < sizeof keys / sizeof keys[0]; i++) {
      signal(keys[i], SIG_DFL);
    }
    // As `POSIX_SPAWN_CLOEXEC_DEFAULT` does, only 0-2 survive `exec`, so the
    // child never holds the master or the report pipe.
    shiba_child_cloexec_all(list, listed, fd_limit, full_sweep);
    // A terminal is one session's controlling terminal, and only its leader
    // may claim one.
    if (setsid() < 0) {
      goto fail;
    }
    int pre_err = shiba_child_pre(pre, pre_len, parent);
    if (pre_err < 0) {
      _exit(127);
    }
    if (pre_err > 0) {
      errno = pre_err;
      goto fail;
    }
    int slave_fd = open(slave, O_RDWR);
    if (slave_fd < 0) {
      goto fail;
    }
    // The session has none yet: this one claims it (Linux already did on
    // `open`, and then this is a no-op).
    if (ioctl(slave_fd, TIOCSCTTY, 0) != 0) {
      goto fail;
    }
    // The size goes on the slave: macOS refuses it on the master (`ENOTTY`).
    struct winsize size;
    memset(&size, 0, sizeof size);
    size.ws_row = (unsigned short)rows;
    size.ws_col = (unsigned short)cols;
    if (ioctl(slave_fd, TIOCSWINSZ, &size) != 0) {
      goto fail;
    }
    if (dup2(slave_fd, 0) < 0 || dup2(slave_fd, 1) < 0 || dup2(slave_fd, 2) < 0) {
      goto fail;
    }
    if (slave_fd > 2) {
      close(slave_fd);
    }
    // After the streams, before `exec`.
    if (pre_len >= 4 && pre[3] >= 0) {
      int confined = shiba_child_landlock((int)pre[3]);
      if (confined != 0) {
        errno = -confined;
        goto fail;
      }
    }
    if (cwd != NULL && chdir(cwd) != 0) {
      goto fail;
    }
    errno = shiba_exec_search(program, argv, envp, path, program_len);
  fail:
    err = errno;
    while (write(report[1], &err, sizeof err) < 0 && errno == EINTR) {
    }
    _exit(127);
  }
  close(report[1]);
  int err = 0;
  ssize_t got;
  do {
    got = read(report[0], &err, sizeof err);
  } while (got < 0 && errno == EINTR);
  close(report[0]);
  if (got == (ssize_t)sizeof err) {
    while (waitpid(pid, NULL, 0) < 0 && errno == EINTR) {
    }
    close(master);
    code = -err;
  } else {
    out[0] = (int32_t)pid;
    shiba_rt_vc_child((int32_t)pid);
    out[1] = master;
  }
  free(envp);
  free(argv);
  return code;
}
/// The foreground process group of the terminal `fd`: what the kernel
/// reports the running job as, which is how a terminal tab tells `cargo build`
/// from a prompt. 0 when `fd` is not a terminal or has no foreground group.
int shiba_rt_pty_foreground_pgrp(int fd) {
  pid_t pgrp = tcgetpgrp(fd);
  return pgrp > 0 ? (int)pgrp : 0;
}

#if defined(__linux__)
/// `/proc/<pid>/cwd`'s or `comm`'s path into `path`, or `-errno`.
static int shiba_proc_path(int32_t pid, const char *leaf, char *path,
                           size_t cap) {
  int written = snprintf(path, cap, "/proc/%ld/%s", (long)pid, leaf);
  return written < 0 || (size_t)written >= cap ? -ENAMETOOLONG : 0;
}
#endif

/// The file name of `pid`'s executable (`"cargo"`, `"vim"`) into `out`
/// (at most `cap` bytes): its length, or `-errno`. A script reports its
/// interpreter, the program actually running. macOS asks `proc_pidpath`;
/// Linux reads `/proc/<pid>/comm`, which ends with a newline.
int shiba_rt_process_name(int32_t pid, char *out, size_t cap) {
  if (cap == 0) {
    return -EINVAL;
  }
#if defined(__APPLE__)
  char path[PROC_PIDPATHINFO_MAXSIZE];
  if (proc_pidpath((int)pid, path, (uint32_t)sizeof path) <= 0) {
    return -errno;
  }
  const char *name = path;
  for (const char *at = path; *at != 0; at++) {
    if (*at == '/') {
      name = at + 1;
    }
  }
  size_t length = strlen(name);
  if (length == 0) {
    return -ENOENT;
  }
  if (length + 1 > cap) {
    return -ENAMETOOLONG;
  }
  memcpy(out, name, length + 1);
  return (int)length;
#else
  char path[64];
  int code = shiba_proc_path(pid, "comm", path, sizeof path);
  if (code != 0) {
    return code;
  }
  int fd = open(path, O_RDONLY | O_CLOEXEC);
  if (fd < 0) {
    return -errno;
  }
  ssize_t got;
  do {
    got = read(fd, out, cap - 1);
  } while (got < 0 && errno == EINTR);
  int saved = errno;
  close(fd);
  if (got < 0) {
    return -saved;
  }
  size_t length = (size_t)got;
  while (length > 0 && (out[length - 1] == '\n' || out[length - 1] == '\r' ||
                        out[length - 1] == ' ' || out[length - 1] == '\t')) {
    length--;
  }
  out[length] = 0;
  // A full buffer may be a cut-off name.
  if (length + 1 >= cap) {
    return -ENAMETOOLONG;
  }
  return (int)length;
#endif
}

/// `pid`'s working directory into `out` (at most `cap` bytes): its
/// length, or `-errno`. macOS asks `proc_pidinfo`; Linux reads the
/// `/proc/<pid>/cwd` link.
int shiba_rt_process_cwd(int32_t pid, char *out, size_t cap) {
  if (cap == 0) {
    return -EINVAL;
  }
#if defined(__APPLE__)
  struct proc_vnodepathinfo info;
  if (proc_pidinfo((int)pid, PROC_PIDVNODEPATHINFO, 0, &info,
                   (int)sizeof info) <= 0) {
    return -errno;
  }
  size_t length = strlen(info.pvi_cdir.vip_path);
  if (length == 0) {
    return -ENOENT;
  }
  if (length + 1 > cap) {
    return -ENAMETOOLONG;
  }
  memcpy(out, info.pvi_cdir.vip_path, length + 1);
  return (int)length;
#else
  char path[64];
  int code = shiba_proc_path(pid, "cwd", path, sizeof path);
  if (code != 0) {
    return code;
  }
  ssize_t length = readlink(path, out, cap);
  if (length < 0) {
    return -errno;
  }
  // A full buffer may be a cut-off target.
  if ((size_t)length >= cap) {
    return -ENAMETOOLONG;
  }
  out[length] = 0;
  return (int)length;
#endif
}
#elif defined(_WIN32)
/// Start `program` on a new pseudo-terminal through ConPTY (win/proc.c and
/// win/pty.c), Windows 10 1809 and later. The child is in a new job, so
/// `signal_group` kills it and everything it started, and its standard
/// streams are the console: no `stdin`/`stdout`/`stderr` options apply. Of
/// the pre-exec options only `setsid` has a Windows meaning, and the job is
/// the group already. `out` receives the pid and the master descriptor (the
/// read end of the console's output pipe, which `write` reaches the console
/// through). Returns 0, or `-errno` (`-ENOSYS` on a Windows without ConPTY).
int shiba_rt_spawn_pty(const char *program, const char *const *args, size_t argc,
                       const char *const *env, size_t envc, int env_clear,
                       const char *cwd, int rows, int cols,
                       const int64_t *pre, size_t pre_len, int32_t *out) {
  out[0] = -1;
  out[1] = -1;
  if (pre_len >= 4 && (pre[1] >= 0 || pre[2] != 0 || pre[3] >= 0 || pre_len > 4)) {
    return -ENOTSUP; // no umask, parent-death signal, Landlock or rlimits
  }
  fflush(stdout);
  int code = shiba_win_spawn_pty(program, args, argc, env, envc, env_clear, cwd, rows, cols, out);
  if (code == 0) {
    shiba_rt_vc_child(out[0]);
  }
  return code;
}

/// A second descriptor on the same pseudo-terminal (win/pty.c), close-on-exec.
/// Returns the descriptor, or `-errno`.
int shiba_rt_pty_dup(int fd) { return shiba_win_pty_dup(fd); }

/// A terminal's foreground group: a Windows console has none, so a terminal
/// tab reports no running job.
int shiba_rt_pty_foreground_pgrp(int fd) {
  (void)fd;
  return 0;
}

/// A process's name: only Linux and macOS are asked.
int shiba_rt_process_name(int32_t pid, char *out, size_t cap) {
  (void)pid;
  (void)out;
  (void)cap;
  return -ENOTSUP;
}

/// A process's working directory: only Linux and macOS are asked.
int shiba_rt_process_cwd(int32_t pid, char *out, size_t cap) {
  (void)pid;
  (void)out;
  (void)cap;
  return -ENOTSUP;
}
#else
/// A pseudo-terminal is a Unix idea; elsewhere starting one fails.
int shiba_rt_spawn_pty(const char *program, const char *const *args, size_t argc,
                       const char *const *env, size_t envc, int env_clear,
                       const char *cwd, int rows, int cols,
                       const int64_t *pre, size_t pre_len, int32_t *out) {
  (void)program;
  (void)args;
  (void)argc;
  (void)env;
  (void)envc;
  (void)env_clear;
  (void)cwd;
  (void)rows;
  (void)cols;
  (void)pre;
  (void)pre_len;
  (void)out;
  return -ENOTSUP;
}

/// A second descriptor for a terminal: there is none to copy.
int shiba_rt_pty_dup(int fd) {
  (void)fd;
  return -ENOTSUP;
}

/// A terminal's foreground group: there is no terminal.
int shiba_rt_pty_foreground_pgrp(int fd) {
  (void)fd;
  return 0;
}

/// A process's name: only Linux and macOS are asked.
int shiba_rt_process_name(int32_t pid, char *out, size_t cap) {
  (void)pid;
  (void)out;
  (void)cap;
  return -ENOTSUP;
}

/// A process's working directory: only Linux and macOS are asked.
int shiba_rt_process_cwd(int32_t pid, char *out, size_t cap) {
  (void)pid;
  (void)out;
  (void)cap;
  return -ENOTSUP;
}
#endif
/* ---- end ---- */

/// Start `program` with `argc` arguments and the `envc` environment entries
/// `env`. `in_mode`/`out_mode`/`err_mode` are 0 inherit, 1 /dev/null, 2 pipe
/// (3 for `err_mode` only: the same place as stdout). `process_group` -1
/// leaves the group alone, 0 starts a new one and a positive value joins that
/// group. `pre`/`pre_len`: the options `shiba_spawn_fork` applies before
/// `exec` (none when 0). `out` receives the pid and the parent's ends of the
/// pipes, -1 where there is none. `creation_flags`: extra `dwCreationFlags`
/// for Windows' `CreateProcessW`, ORed with its own; ignored elsewhere.
/// Returns 0, or `-errno`.
int shiba_rt_spawn(const char *program, const char *const *args, size_t argc,
                   const char *const *env, size_t envc, int env_clear,
                   const char *cwd, int in_mode, int out_mode, int err_mode,
                   int process_group, const int64_t *pre, size_t pre_len,
                   uint32_t creation_flags, int32_t *out) {
#ifndef _WIN32
  (void)creation_flags;
#endif
#ifdef __wasi__
  (void)program;
  (void)args;
  (void)argc;
  (void)env;
  (void)envc;
  (void)env_clear;
  (void)cwd;
  (void)in_mode;
  (void)out_mode;
  (void)err_mode;
  (void)process_group;
  (void)pre;
  (void)pre_len;
  (void)creation_flags;
  (void)out;
  static const char unsupported[] =
      "process spawning is not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#elif defined(_WIN32)
  // win/proc.c. Of the pre-exec options only `setsid` has a Windows meaning (a
  // new group); a umask, a parent-death signal, Landlock and rlimits do not.
  int session = pre_len >= 4 && pre[0] != 0;
  if (pre_len >= 4 && (pre[1] >= 0 || pre[2] != 0 || pre[3] >= 0 || pre_len > 4)) {
    return -ENOTSUP;
  }
  fflush(stdout);
  int code = shiba_win_spawn(program, args, argc, env, envc, env_clear, cwd, in_mode, out_mode,
                             err_mode, process_group, session, creation_flags, out);
  if (code == 0) {
    shiba_rt_vc_child(out[0]);
  }
  return code;
#else
  out[1] = -1;
  out[2] = -1;
  out[3] = -1;
  if (argc > SIZE_MAX / sizeof(char *) - 2) {
    return -E2BIG;
  }
  char **argv = malloc((argc + 2) * sizeof(char *));
  if (argv == NULL) {
    return -ENOMEM;
  }
  argv[0] = (char *)program;
  for (size_t i = 0; i < argc; i++) {
    argv[i + 1] = (char *)args[i];
  }
  argv[argc + 1] = NULL;
  char **envp = shiba_build_env(env, envc, env_clear);
  if (envp == NULL) {
    free(argv);
    return -ENOMEM;
  }
  int in_pipe[2] = {-1, -1};
  int out_pipe[2] = {-1, -1};
  int err_pipe[2] = {-1, -1};
  int code = 0;
  if (in_mode == 2) {
    code = shiba_pipe(in_pipe);
  }
  if (code == 0 && out_mode == 2) {
    code = shiba_pipe(out_pipe);
  }
  if (code == 0 && err_mode == 2) {
    code = shiba_pipe(err_pipe);
  }
  pid_t child = 0;
#ifdef SHIBA_SPAWN_FORK
  int fork_default = cwd != NULL;
#else
  int fork_default = 0;
#endif
#if !defined(__linux__)
  if (pre_len >= 4 && pre[2] != 0) {
    code = -ENOTSUP; // no parent-death signal outside Linux
  }
  if (pre_len >= 4 && pre[3] >= 0) {
    code = -ENOTSUP; // no Landlock outside Linux
  }
#endif
  if (code == 0 && (fork_default || pre_len > 0)) {
    fflush(stdout);
    code = shiba_spawn_fork(program, argv, envp, cwd, in_mode, out_mode, err_mode,
                            in_pipe[0], out_pipe[1], err_pipe[1], process_group,
                            pre, pre_len, &child);
    goto spawned;
  }
  posix_spawn_file_actions_t actions;
  posix_spawnattr_t attr;
  int actions_ready = 0;
  int attr_ready = 0;
  if (code == 0) {
    code = -posix_spawn_file_actions_init(&actions);
    actions_ready = code == 0;
  }
  if (code == 0) {
    code = -posix_spawnattr_init(&attr);
    attr_ready = code == 0;
  }
  if (code == 0) {
#ifdef __APPLE__
    // Every fd not named below is closed in the child, so the standard
    // streams it inherits must be named.
    if (in_mode == 0) {
      posix_spawn_file_actions_addinherit_np(&actions, 0);
    }
    if (out_mode == 0) {
      posix_spawn_file_actions_addinherit_np(&actions, 1);
    }
    if (err_mode == 0) {
      posix_spawn_file_actions_addinherit_np(&actions, 2);
    }
#endif
    if (in_mode == 1) {
      posix_spawn_file_actions_addopen(&actions, 0, "/dev/null", O_RDONLY, 0);
    } else if (in_mode == 2) {
      posix_spawn_file_actions_adddup2(&actions, in_pipe[0], 0);
      posix_spawn_file_actions_addclose(&actions, in_pipe[0]);
    }
    if (out_mode == 1) {
      posix_spawn_file_actions_addopen(&actions, 1, "/dev/null", O_WRONLY, 0);
    } else if (out_mode == 2) {
      posix_spawn_file_actions_adddup2(&actions, out_pipe[1], 1);
      posix_spawn_file_actions_addclose(&actions, out_pipe[1]);
    }
    if (err_mode == 3) {
      posix_spawn_file_actions_adddup2(&actions, 1, 2);
    } else if (err_mode == 1) {
      posix_spawn_file_actions_addopen(&actions, 2, "/dev/null", O_WRONLY, 0);
    } else if (err_mode == 2) {
      posix_spawn_file_actions_adddup2(&actions, err_pipe[1], 2);
      posix_spawn_file_actions_addclose(&actions, err_pipe[1]);
    }
#if defined(__APPLE__) && defined(__MAC_OS_X_VERSION_MIN_REQUIRED) && __MAC_OS_X_VERSION_MIN_REQUIRED >= 260000
    if (cwd != NULL) {
      posix_spawn_file_actions_addchdir(&actions, cwd);
    }
#elif defined(__APPLE__) || defined(__GLIBC__)
    if (cwd != NULL) {
      posix_spawn_file_actions_addchdir_np(&actions, cwd);
    }
#endif
    // The parent ignores `SIGPIPE` (entry.c); the child gets the default back
    // so a shell pipeline behaves.
    sigset_t defaults;
    sigemptyset(&defaults);
    sigaddset(&defaults, SIGPIPE);
    posix_spawnattr_setsigdefault(&attr, &defaults);
    sigset_t no_mask;
    sigemptyset(&no_mask);
    posix_spawnattr_setsigmask(&attr, &no_mask);
    short flags = POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK;
#ifdef __APPLE__
    flags |= POSIX_SPAWN_CLOEXEC_DEFAULT;
#endif
    if (process_group >= 0) {
      posix_spawnattr_setpgroup(&attr, (pid_t)process_group);
      flags |= POSIX_SPAWN_SETPGROUP;
    }
    posix_spawnattr_setflags(&attr, flags);
  }
  if (code == 0) {
    fflush(stdout);
    int rc = posix_spawnp(&child, program, &actions, &attr, argv, envp);
    code = rc == 0 ? 0 : -rc;
  }
  if (actions_ready) {
    posix_spawn_file_actions_destroy(&actions);
  }
  if (attr_ready) {
    posix_spawnattr_destroy(&attr);
  }
spawned:
  if (in_pipe[0] >= 0) {
    close(in_pipe[0]);
  }
  if (out_pipe[1] >= 0) {
    close(out_pipe[1]);
  }
  if (err_pipe[1] >= 0) {
    close(err_pipe[1]);
  }
  if (code != 0) {
    if (in_pipe[1] >= 0) {
      close(in_pipe[1]);
    }
    if (out_pipe[0] >= 0) {
      close(out_pipe[0]);
    }
    if (err_pipe[0] >= 0) {
      close(err_pipe[0]);
    }
  } else {
    out[0] = (int32_t)child;
    shiba_rt_vc_child((int32_t)child);
    out[1] = in_pipe[1];
    out[2] = out_pipe[0];
    out[3] = err_pipe[0];
  }
  free(envp);
  free(argv);
  return code;
#endif
}

/// Reap `pid`: 1 when it finished (`status[0]` is the exit code or 128 +
/// signal, `status[1]` the signal or 0, `status[2]` 1 when it dumped core),
/// 0 when `nohang` and it still runs, or `-errno`.
int shiba_rt_wait(int pid, int nohang, int32_t *status) {
#ifdef __wasi__
  (void)pid;
  (void)nohang;
  (void)status;
  static const char unsupported[] = "processes are not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#elif defined(_WIN32)
  int code;
  SHIBA_BLOCKING(code = shiba_win_wait(pid, nohang, status));
  return code;
#else
  int state = 0;
  pid_t got;
  SHIBA_BLOCKING(do {
    got = waitpid((pid_t)pid, &state, nohang ? WNOHANG : 0);
  } while (got < 0 && errno == EINTR));
  if (got < 0) {
    return -errno;
  }
  if (got == 0) {
    return 0;
  }
  if (WIFEXITED(state)) {
    status[0] = WEXITSTATUS(state);
    status[1] = 0;
    status[2] = 0;
  } else if (WIFSIGNALED(state)) {
    status[0] = 128 + WTERMSIG(state);
    status[1] = WTERMSIG(state);
#ifdef WCOREDUMP
    status[2] = WCOREDUMP(state) ? 1 : 0;
#else
    status[2] = 0;
#endif
  } else {
    status[0] = -1;
    status[1] = 0;
    status[2] = 0;
  }
  return 1;
#endif
}

/// Send `sig` to `pid`, or to the process group when it is negative. Returns
/// 0, or `-errno`.
int shiba_rt_kill(int pid, int sig) {
#ifdef __wasi__
  (void)pid;
  (void)sig;
  static const char unsupported[] = "signals are not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#elif defined(_WIN32)
  return shiba_win_kill(pid, sig);
#else
  return kill((pid_t)pid, sig) == 0 ? 0 : -errno;
#endif
}

/// Wait up to `timeout_ms` for `fd` to have bytes: 1 ready, 0 timed out, or
/// `-errno`.
int shiba_rt_poll_read(int fd, int timeout_ms) {
#ifdef __wasi__
  (void)fd;
  (void)timeout_ms;
  static const char unsupported[] = "pipes are not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#else
  struct pollfd waiting;
  waiting.fd = fd;
  waiting.events = POLLIN;
  waiting.revents = 0;
  int rc;
  SHIBA_BLOCKING(do {
    rc = poll(&waiting, 1, timeout_ms);
  } while (rc < 0 && errno == EINTR));
  if (rc < 0) {
    return -errno;
  }
  return rc == 0 ? 0 : 1;
#endif
}

/// `places` values that ask for the shortest round-trip text (f64 / f32).
#define SHIBA_FMT_SHORT_F32 ((size_t)-2)
/// The same for JSON (-3 is f64), where a tie goes to the even digit.
#define SHIBA_FMT_JSON_F32 ((size_t)-4)

/// The fewest digits that read back as `value`, as `%e` writes them. Halfway
/// between two such texts `up` takes the one away from zero, as Rust's
/// `Display` does, and otherwise the even one, as `serde_json` does.
static void shiba_short_digits(double value, int single, int up, char *text, size_t cap) {
  int digits = 0;
  for (; digits <= 17; digits++) {
    snprintf(text, cap, "%.*e", digits, value);
    double back = strtod(text, NULL);
    if (single ? (float)back == (float)value : back == value) {
      break;
    }
  }
  // Only a value with one digit more than a type always keeps can be halfway.
  if (!up || digits > 17 || digits < (single ? 5 : 14)) {
    return;
  }
  char exact[80];
  snprintf(exact, sizeof exact, "%.*e", digits + 40, value);
  size_t last = (size_t)(value < 0) + 1 + (size_t)digits;
  const char *rest = exact + last + 1;
  if (rest[0] != '5' || strspn(rest + 1, "0") != 39 || exact[last] != text[last]) {
    return;
  }
  // `%e` rounded down to an even digit, so one more does not carry.
  text[last]++;
  double back = strtod(text, NULL);
  if (single ? (float)back != (float)value : back != value) {
    text[last]--;
  }
}

/// Shortest positional decimal that parses back to `value` (as a float when
/// `single`); a whole number keeps a `.0`.
static size_t shiba_fmt_shortest(double value, int single, char *out, size_t cap) {
  char text[48];
  shiba_short_digits(value, single, 1, text, sizeof text);
  char *p = text;
  char buf[400];
  size_t n = 0;
  if (*p == '-') {
    buf[n++] = '-';
    p++;
  }
  char digs[24];
  int nd = 0;
  while (*p != 'e') {
    if (*p != '.') {
      digs[nd++] = *p;
    }
    p++;
  }
  int exp = atoi(p + 1);
  while (nd > 1 && digs[nd - 1] == '0') {
    nd--;
  }
  if (exp < 0) {
    buf[n++] = '0';
    buf[n++] = '.';
    for (int i = 0; i < -exp - 1; i++) {
      buf[n++] = '0';
    }
    for (int i = 0; i < nd; i++) {
      buf[n++] = digs[i];
    }
  } else {
    for (int i = 0; i <= exp || i < nd; i++) {
      if (i == exp + 1) {
        buf[n++] = '.';
      }
      buf[n++] = i < nd ? digs[i] : '0';
    }
    if (nd <= exp + 1) {
      buf[n++] = '.';
      buf[n++] = '0';
    }
  }
  if (n <= cap) {
    memcpy(out, buf, n);
  }
  return n;
}

/// `value` with `places` digits after the point, as C's `%.*f` writes it, but
/// `NaN`, `inf` and `-inf` spelled out. Writes at most `cap` bytes to `out`
/// and returns the length the full text needs.
size_t shiba_rt_fmt_f64(double value, size_t places, char *out, size_t cap) {
  const char *word = NULL;
  if (isnan(value)) {
    word = "NaN";
  } else if (isinf(value)) {
    word = value < 0 ? "-inf" : "inf";
  }
  if (word != NULL) {
    size_t len = strlen(word);
    if (cap >= len) {
      memcpy(out, word, len);
    }
    return len;
  }
  if (places >= SHIBA_FMT_SHORT_F32) {
    return shiba_fmt_shortest(value, places == SHIBA_FMT_SHORT_F32, out, cap);
  }
  if (places > 100000) {
    places = 100000;
  }
  int need = snprintf(out, cap, "%.*f", (int)places, value);
  return need < 0 ? 0 : (size_t)need;
}

/// `value` in scientific notation the way Rust's `{:e}` writes it (`1.5e3`,
/// `1e-7`): `places` digits after the point, or the fewest that read back as
/// the same value when `places` is a `SHIBA_FMT_SHORT_*`. Writes at most `cap`
/// bytes to `out` and returns the length the full text needs.
size_t shiba_rt_fmt_f64_exp(double value, size_t places, char *out, size_t cap) {
  const char *word = NULL;
  if (isnan(value)) {
    word = "NaN";
  } else if (isinf(value)) {
    word = value < 0 ? "-inf" : "inf";
  }
  char text[352];
  char buf[352];
  size_t n = 0;
  if (word != NULL) {
    n = strlen(word);
    memcpy(buf, word, n);
  } else {
    if (places >= SHIBA_FMT_JSON_F32) {
      int single = places == SHIBA_FMT_SHORT_F32 || places == SHIBA_FMT_JSON_F32;
      shiba_short_digits(value, single, places >= SHIBA_FMT_SHORT_F32, text, sizeof text);
    } else {
      if (places > 300) {
        places = 300;
      }
      snprintf(text, sizeof text, "%.*e", (int)places, value);
    }
    char *e = strchr(text, 'e');
    if (e == NULL) {
      return 0;
    }
    n = (size_t)(e - text);
    memcpy(buf, text, n);
    n += (size_t)snprintf(buf + n, sizeof buf - n, "e%d", atoi(e + 1));
  }
  if (n <= cap) {
    memcpy(out, buf, n);
  }
  return n;
}

#ifdef _WIN32
// The UCRT's `strtod` reads 768 significant digits and drops the rest, so a
// decimal a hair above a halfway point between two doubles (which has at most
// 768 digits) rounds down to the even neighbour. `past_halfway` finds those
// by an exact comparison; it needs no division, only multiplication by small
// numbers on an array of 32-bit words.
typedef struct {
  uint32_t *word;
  size_t used;
  size_t cap;
} wide_int;

static int wide_mul_add(wide_int *n, uint32_t factor, uint32_t add) {
  uint64_t carry = add;
  for (size_t at = 0; at < n->used; at++) {
    uint64_t cell = (uint64_t)n->word[at] * factor + carry;
    n->word[at] = (uint32_t)cell;
    carry = cell >> 32;
  }
  if (carry != 0) {
    if (n->used == n->cap) {
      size_t cap = n->cap == 0 ? 64 : n->cap * 2;
      uint32_t *more = (uint32_t *)realloc(n->word, cap * sizeof(uint32_t));
      if (more == NULL) {
        return 0;
      }
      n->word = more;
      n->cap = cap;
    }
    n->word[n->used++] = (uint32_t)carry;
  }
  return 1;
}

static int wide_mul_pow(wide_int *n, uint32_t base, long times) {
  // `times` multiplications by `base`, in steps that fit 32 bits.
  uint32_t step = base;
  long per = 1;
  while ((uint64_t)step * base <= 0xFFFFFFFFu) {
    step *= base;
    per++;
  }
  for (; times >= per; times -= per) {
    if (!wide_mul_add(n, step, 0)) {
      return 0;
    }
  }
  for (; times > 0; times--) {
    if (!wide_mul_add(n, base, 0)) {
      return 0;
    }
  }
  return 1;
}

static int wide_equal(const wide_int *a, const wide_int *b) {
  size_t x = a->used, y = b->used;
  while (x > 0 && a->word[x - 1] == 0) {
    x--;
  }
  while (y > 0 && b->word[y - 1] == 0) {
    y--;
  }
  return x == y && (x == 0 || memcmp(a->word, b->word, x * sizeof(uint32_t)) == 0);
}

/// Whether the decimal `text` (validated, with more than 768 significant
/// digits) lies above the halfway point `(2m+1) * 2**(k-1)` that its first 768
/// digits name exactly, for the float `rounded` (`single`: an `f32`) made of
/// `m * 2**k`: such a value rounds up to the next float, not to even.
static int past_halfway(const char *text, size_t len, int single, double rounded) {
  enum { MAX_DIGITS = 768 };
  uint64_t bits;
  uint64_t m;
  long k;
  if (single) {
    float narrow = (float)rounded;
    uint32_t raw;
    memcpy(&raw, &narrow, sizeof raw);
    uint32_t exponent = (raw >> 23) & 0xFF;
    if (exponent == 0xFF) {
      return 0;
    }
    m = (raw & 0x7FFFFF) | (exponent == 0 ? 0 : 1u << 23);
    k = (exponent == 0 ? 1 : (long)exponent) - 150;
  } else {
    memcpy(&bits, &rounded, sizeof bits);
    uint64_t exponent = (bits >> 52) & 0x7FF;
    if (exponent == 0x7FF) {
      return 0;
    }
    m = (bits & 0xFFFFFFFFFFFFFull) | (exponent == 0 ? 0 : 1ull << 52);
    k = (exponent == 0 ? 1 : (long)exponent) - 1075;
  }
  size_t mantissa_end = len;
  for (size_t at = 0; at < len; at++) {
    if (text[at] == 'e' || text[at] == 'E') {
      mantissa_end = at;
      break;
    }
  }
  long exponent10 = mantissa_end < len ? strtol(text + mantissa_end + 1, NULL, 10) : 0;
  size_t dot = mantissa_end;
  for (size_t at = 0; at < mantissa_end; at++) {
    if (text[at] == '.') {
      dot = at;
      break;
    }
  }
  size_t seen = 0, cut = mantissa_end;
  for (size_t at = 0; at < mantissa_end; at++) {
    if (text[at] >= '0' && text[at] <= '9' && (seen > 0 || text[at] != '0')) {
      if (seen == MAX_DIGITS) {
        cut = at;
        break;
      }
      seen++;
    }
  }
  int tail = 0;
  for (size_t at = cut; at < mantissa_end; at++) {
    tail |= text[at] >= '1' && text[at] <= '9';
  }
  if (cut == mantissa_end || !tail) {
    return 0;
  }
  // The kept digits, and the power of ten they are scaled by.
  wide_int kept = {NULL, 0, 0};
  wide_int half = {NULL, 0, 0};
  long fraction = 0;
  int equal = 0;
  for (size_t at = 0; at < cut; at++) {
    if (text[at] >= '0' && text[at] <= '9') {
      if (!wide_mul_add(&kept, 10, (uint32_t)(text[at] - '0'))) {
        goto done;
      }
      fraction += at > dot;
    }
  }
  long scale = exponent10 - fraction;
  if (dot > cut) {
    for (size_t at = cut; at < dot; at++) {
      scale++;
    }
  }
  // `kept * 10**scale == (2m + 1) * 2**(k-1)`, both sides made whole.
  long two = k - 1;
  if (scale < -1500 || scale > 1500 || two < -1500 || two > 1500) {
    goto done;
  }
  uint64_t odd = 2 * m + 1;
  half.word = (uint32_t *)malloc(2 * sizeof(uint32_t));
  if (half.word == NULL) {
    goto done;
  }
  half.word[0] = (uint32_t)odd;
  half.word[1] = (uint32_t)(odd >> 32);
  half.used = half.cap = 2;
  wide_int *grown_left = &kept;
  wide_int *grown_right = &half;
  if (scale < 0 ? !wide_mul_pow(grown_right, 10, -scale) : !wide_mul_pow(grown_left, 10, scale)) {
    goto done;
  }
  if (two < 0 ? !wide_mul_pow(grown_left, 2, -two) : !wide_mul_pow(grown_right, 2, two)) {
    goto done;
  }
  equal = wide_equal(&kept, &half);
done:
  free(kept.word);
  free(half.word);
  return equal;
}
#endif

/// Parse the `len` bytes at `ptr` as Rust's `str::parse::<f64>` (`single`: as
/// `f32`, rounded once, stored widened in `out`); 0 when they are not exactly
/// `[+-](inf|infinity|nan|digits[.digits][e[+-]digits])` (ASCII, either case,
/// at least one mantissa digit). The text is validated here, rounding is libc's
/// correctly rounded `strtod`/`strtof`.
int shiba_rt_parse_float(const char *ptr, size_t len, int single, double *out) {
  size_t i = 0;
  int negative = 0;
  if (i < len && (ptr[i] == '+' || ptr[i] == '-')) {
    negative = ptr[i] == '-';
    i++;
  }
  size_t rest = len - i;
  const char *word = ptr + i;
  if ((rest == 3 && strncasecmp(word, "inf", 3) == 0) ||
      (rest == 8 && strncasecmp(word, "infinity", 8) == 0)) {
    *out = negative ? -INFINITY : INFINITY;
    return 1;
  }
  if (rest == 3 && strncasecmp(word, "nan", 3) == 0) {
    *out = NAN;
    return 1;
  }
  size_t digits = 0;
  while (i < len && ptr[i] >= '0' && ptr[i] <= '9') {
    i++;
    digits++;
  }
  if (i < len && ptr[i] == '.') {
    i++;
    while (i < len && ptr[i] >= '0' && ptr[i] <= '9') {
      i++;
      digits++;
    }
  }
  if (digits == 0) {
    return 0;
  }
  if (i < len && (ptr[i] == 'e' || ptr[i] == 'E')) {
    i++;
    if (i < len && (ptr[i] == '+' || ptr[i] == '-')) {
      i++;
    }
    size_t exp_digits = 0;
    while (i < len && ptr[i] >= '0' && ptr[i] <= '9') {
      i++;
      exp_digits++;
    }
    if (exp_digits == 0) {
      return 0;
    }
  }
  if (i != len) {
    return 0;
  }
  char small[64];
  char *buf = len < sizeof small ? small : (char *)malloc(len + 1);
  if (buf == NULL) {
    return 0;
  }
  memcpy(buf, ptr, len);
  buf[len] = '\0';
  *out = single ? (double)strtof(buf, NULL) : strtod(buf, NULL);
#ifdef _WIN32
  if (len > 768 && past_halfway(buf, len, single, *out)) {
    // One float up in magnitude: the sign bit is apart from the rest.
    if (single) {
      float narrow = (float)*out;
      uint32_t raw;
      memcpy(&raw, &narrow, sizeof raw);
      raw += 1;
      memcpy(&narrow, &raw, sizeof raw);
      *out = (double)narrow;
    } else {
      uint64_t raw;
      memcpy(&raw, out, sizeof raw);
      raw += 1;
      memcpy(out, &raw, sizeof raw);
    }
  }
#endif
  if (buf != small) {
    free(buf);
  }
  return 1;
}

/// The monotonic clock, in nanoseconds.
// The virtual clock (thread.c).
extern uint64_t shiba_rt_vc_now;
extern uint64_t shiba_rt_vc_offset;

uint64_t shiba_rt_clock_mono_ns(void) {
  int mode = __atomic_load_n(&shiba_rt_vc_mode, __ATOMIC_RELAXED);
  if (mode == 1) {
    __atomic_thread_fence(__ATOMIC_ACQUIRE);
    return __atomic_load_n(&shiba_rt_vc_now, __ATOMIC_RELAXED);
  }
  struct timespec now;
  clock_gettime(CLOCK_MONOTONIC, &now);
  uint64_t ns = (uint64_t)now.tv_sec * 1000000000ull + (uint64_t)now.tv_nsec;
  if (mode == 2) {
    __atomic_thread_fence(__ATOMIC_ACQUIRE);
    ns += __atomic_load_n(&shiba_rt_vc_offset, __ATOMIC_RELAXED);
  }
  return ns;
}

/// A compiler barrier: the call may not be removed, and the value the caller
/// passed by address stays in memory. `std::test::black_box` is built on it,
/// because a shiba function returning its argument is something LLVM reads
/// through -- `black_box(2) * 2` folded to `4` and `shibac bench` measured an
/// empty loop.
void shiba_rt_black_box(void *pointer) {
#if defined(__GNUC__) || defined(__clang__)
  __asm__ __volatile__("" : : "r"(pointer) : "memory");
#else
  static volatile void *sink;
  sink = pointer;
#endif
}

/// The local time zone's offset from UTC at `seconds` since the epoch, in
/// seconds east of it. Zero where the platform has no zones.
int shiba_rt_local_offset(int64_t seconds) {
  time_t when = (time_t)seconds;
  struct tm parts;
  if (localtime_r(&when, &parts) == NULL) {
    return 0;
  }
#if defined(__wasi__)
  return 0;
#elif defined(_WIN32)
  // `struct tm` has no `tm_gmtoff`: the local fields read as UTC, less the time.
  return (int)(_mkgmtime(&parts) - when);
#else
  return (int)parts.tm_gmtoff;
#endif
}

/// The wall clock, as seconds and nanoseconds since the Unix epoch.
void shiba_rt_clock_real(uint64_t *seconds, uint32_t *nanos) {
  struct timespec now;
  clock_gettime(CLOCK_REALTIME, &now);
  *seconds = (uint64_t)now.tv_sec;
  *nanos = (uint32_t)now.tv_nsec;
}

/// `value` as the shortest decimal text that parses back to the same double,
/// in `out` (at most `cap` bytes); the length the whole text needs comes back.
size_t shiba_rt_fmt_f64_short(double value, char *out, size_t cap) {
  char text[40];
  int len = 0;
  for (int digits = 1; digits <= 17; digits++) {
    len = snprintf(text, sizeof text, "%.*g", digits, value);
    if (strtod(text, NULL) == value) {
      break;
    }
  }
  if (len < 0) {
    return 0;
  }
  if ((size_t)len <= cap) {
    memcpy(out, text, (size_t)len);
  }
  return (size_t)len;
}

static uint64_t shiba_hash_seed_value = 0;
// Made from the seed when a map first asks for it; 0 before that.
static uint64_t shiba_hash_key_value = 0;
static int shiba_hash_seeded = 0;
static pthread_once_t shiba_hash_once = PTHREAD_ONCE_INIT;

/// Whether the multiples of `key` spread evenly over the top bits: no
/// quotient of the continued fraction of `key` / 2^64 is above 9, up to a
/// denominator of 2^22. The same for 2 * `key` and 4 * `key`.
static int shiba_hash_key_spreads(uint64_t key) {
  for (int twice = 0; twice < 3; twice++) {
    uint64_t low = key << twice;
    if (low == 0) {
      return 0;
    }
    // 2^64 / low, in 64 bits.
    uint64_t quotient = (0 - low) / low + 1;
    uint64_t high = low;
    low = (0 - low) % low;
    uint64_t before = 1;
    uint64_t denominator = quotient;
    while (quotient <= 9 && low != 0 && denominator < (1u << 22)) {
      quotient = high / low;
      uint64_t rest = high % low;
      high = low;
      low = rest;
      uint64_t next = quotient * denominator + before;
      before = denominator;
      denominator = next;
    }
    if (quotient > 9) {
      return 0;
    }
  }
  return 1;
}

/// The first odd key a splitmix64 sequence from `seed` gives that spreads
/// well: about one in 240 does, so some 55 of its bits stay unknown.
uint64_t shiba_rt_hash_key_from(uint64_t seed) {
  for (;;) {
    seed += 0x9e3779b97f4a7c15ULL;
    uint64_t key = seed;
    key = (key ^ (key >> 30)) * 0xbf58476d1ce4e5b9ULL;
    key = (key ^ (key >> 27)) * 0x94d049bb133111ebULL;
    key = (key ^ (key >> 31)) | 1;
    if (shiba_hash_key_spreads(key)) {
      return key;
    }
  }
}

static void shiba_hash_seed_init(void) {
  {
    uint64_t seed = 0;
    const char *pinned = getenv("SHIBA_HASH_SEED");
    if (pinned != NULL && *pinned != 0) {
      seed = strtoull(pinned, NULL, 0);
    } else {
#if defined(__APPLE__)
      arc4random_buf(&seed, sizeof seed);
#elif defined(__wasi__)
      if (getentropy(&seed, sizeof seed) != 0) {
        seed = (uint64_t)time(NULL) ^ (uint64_t)(uintptr_t)&seed;
      }
#else
      if (getrandom(&seed, sizeof seed, 0) != (ssize_t)sizeof seed) {
        seed = (uint64_t)time(NULL) ^ (uint64_t)(uintptr_t)&seed;
      }
#endif
    }
    shiba_hash_seed_value = seed;
    __atomic_store_n(&shiba_hash_key_value, 0, __ATOMIC_RELAXED);
    __atomic_store_n(&shiba_hash_seeded, 1, __ATOMIC_RELEASE);
  }
}

/// Fill `buf` with `len` bytes from the OS CSPRNG. Returns 0, or `-errno`.
int shiba_rt_random_fill(uint8_t *buf, size_t len) {
#if defined(__APPLE__)
  arc4random_buf(buf, len);
  return 0;
#elif defined(__linux__)
  while (len > 0) {
    ssize_t got = getrandom(buf, len, 0);
    if (got < 0) {
      if (errno == EINTR) {
        continue;
      }
      return -errno;
    }
    buf += got;
    len -= (size_t)got;
  }
  return 0;
#else
  // getentropy takes at most 256 bytes (WASI's `random_get` behind it).
  while (len > 0) {
    size_t chunk = len < 256 ? len : 256;
    if (getentropy(buf, chunk) != 0) {
      return -errno;
    }
    buf += chunk;
    len -= chunk;
  }
  return 0;
#endif
}

/// Draw the seed now, before the program can change its environment. `main`
/// calls this before the program starts; a library with no entry point gets it
/// from `shiba_rt_hash_key`.
void shiba_rt_hash_init(void) {
  if (!__atomic_load_n(&shiba_hash_seeded, __ATOMIC_ACQUIRE)) {
    pthread_once(&shiba_hash_once, shiba_hash_seed_init);
  }
}

/// A fork server's child draws its own seed, as a spawned run would.
void shiba_rt_hash_reseed(void) {
  shiba_rt_hash_init();
  shiba_hash_seed_init();
}

#if !defined(__wasi__) && !defined(_WIN32)
#include <sys/socket.h>

static int serve_wake[2];

/// A test child's exit wakes the server's `poll` through a pipe.
static void serve_child_exited(int sig) {
  (void)sig;
  int saved = errno;
  char byte = 0;
  (void)!write(serve_wake[1], &byte, 1);
  errno = saved;
}

static volatile pid_t serve_child;

/// Whether the child `pid` ended (`info` says how), without reaping it; -1 on an error.
/// macOS reports a stopped one here too. Async-signal-safe.
static int serve_ended(pid_t pid, siginfo_t *info) {
  memset(info, 0, sizeof *info);
  if (waitid(P_PID, (id_t)pid, info, WEXITED | WNOHANG | WNOWAIT) < 0) {
    return errno == EINTR ? 0 : -1;
  }
  return info->si_pid == pid && (info->si_code == CLD_EXITED || info->si_code == CLD_KILLED ||
                                 info->si_code == CLD_DUMPED);
}

/// Kill the test `pid`, a child not waited for yet, and its group, then reap it.
/// Until then its number names no other group. Async-signal-safe.
static void serve_end(pid_t pid) {
  kill(-pid, SIGKILL);
  kill(pid, SIGKILL);
  siginfo_t info;
  while (serve_ended(pid, &info) == 0) {
    poll(NULL, 0, 1);
  }
#ifdef __APPLE__
  // A fork during the kill adds a process that it misses. Linux ends such a fork.
  // EPERM: only the zombie is left. For a second at most.
  for (int i = 0; i < 1000 && kill(-pid, SIGKILL) == 0; i++) {
    poll(NULL, 0, 1);
  }
#endif
  serve_child = 0;
  while (waitpid(pid, NULL, 0) < 0 && errno == EINTR) {
  }
}

/// The test runs in its own group, so a group signal to the harness
/// misses it: take it down, then die of the signal.
static void serve_terminated(int sig) {
  pid_t pid = serve_child;
  if (pid > 0) {
    serve_end(pid);
  }
  signal(sig, SIG_DFL);
  raise(sig);
}

/// `argv0 --shiba-fork-server`, started by `shibac test` with a socket
/// as fd 0, entered through `shiba_rt_fork_server`. Each message is a test index carrying the test's stdout and
/// stderr fds; a forked child returns from here to run it as `argv0 <index>`
/// would, or after ` new` is that program. The server replies with its wait status. EOF ends the server,
/// and during a test it kills that test and its process group. What a test leaves running in
/// its group is killed at the next message or EOF.
/// No thread exists before the fork: this runs ahead of the tests.
static void serve(char *argv0) {
  static char index[32];
  static char *args[3];
  // A pipe another `shibac` thread had open while spawning us would keep
  // that test's output from ending: keep only fds 0-2.
#ifdef __APPLE__
  DIR *open_fds = opendir("/dev/fd");
#else
  DIR *open_fds = opendir("/proc/self/fd");
#endif
  if (open_fds != NULL) {
    int fds[256];
    int count = 0;
    struct dirent *entry;
    while ((entry = readdir(open_fds)) != NULL && count < 256) {
      int fd = atoi(entry->d_name);
      if (fd > 2 && fd != dirfd(open_fds)) {
        fds[count++] = fd;
      }
    }
    closedir(open_fds);
    for (int i = 0; i < count; i++) {
      close(fds[i]);
    }
  }
  if (pipe(serve_wake) != 0) {
    _exit(6);
  }
  for (int i = 0; i < 2; i++) {
    fcntl(serve_wake[i], F_SETFD, FD_CLOEXEC);
    fcntl(serve_wake[i], F_SETFL, O_NONBLOCK);
  }
  struct sigaction on_exit;
  memset(&on_exit, 0, sizeof on_exit);
  on_exit.sa_handler = serve_child_exited;
  sigemptyset(&on_exit.sa_mask);
  on_exit.sa_flags = SA_RESTART | SA_NOCLDSTOP;
  sigaction(SIGCHLD, &on_exit, NULL);
  // An inherited SIG_IGN (`nohup`) stays.
  int caught[3] = {SIGINT, SIGTERM, SIGHUP};
  for (int i = 0; i < 3; i++) {
    struct sigaction old;
    if (sigaction(caught[i], NULL, &old) == 0 && old.sa_handler == SIG_IGN) {
      continue;
    }
    signal(caught[i], serve_terminated);
  }
  // Ready: a test's time limit starts after this, not at our first exec.
  if (write(0, "\n", 1) != 1) {
    _exit(0);
  }
  pid_t left = 0; // The last test, not reaped, if something of its group may still run
  for (;;) {
    char text[32];
    int fds[2];
    struct iovec iov = {text, sizeof text - 1};
    union {
      struct cmsghdr header;
      char space[CMSG_SPACE(sizeof fds)];
    } control;
    struct msghdr msg;
    memset(&msg, 0, sizeof msg);
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.space;
    msg.msg_controllen = sizeof control.space;
    ssize_t got;
    do {
      got = recvmsg(0, &msg, 0);
    } while (got < 0 && errno == EINTR);
    if (left > 0) {
      serve_end(left);
      left = 0;
    }
    if (got <= 0) {
      _exit(0);
    }
    struct cmsghdr *header = CMSG_FIRSTHDR(&msg);
    if (header == NULL || header->cmsg_level != SOL_SOCKET ||
        header->cmsg_type != SCM_RIGHTS ||
        header->cmsg_len != CMSG_LEN(sizeof fds)) {
      _exit(2);
    }
    memcpy(fds, CMSG_DATA(header), sizeof fds);
    text[got] = 0;
    char *fresh = strstr(text, " new");
    if (fresh != NULL) {
      *fresh = 0;
    }
    // No signal finds a test that `serve_child` does not name.
    sigset_t held, mask;
    sigemptyset(&held);
    for (int i = 0; i < 3; i++) {
      sigaddset(&held, caught[i]);
    }
    sigprocmask(SIG_BLOCK, &held, &mask);
    pid_t pid = fork();
    if (pid == 0) {
      setpgid(0, 0); // The test and what it spawns die as a group
      int null = open("/dev/null", O_RDWR);
      if (null < 0 || dup2(null, 0) < 0 || dup2(fds[0], 1) < 0 ||
          dup2(fds[1], 2) < 0) {
        _exit(127);
      }
      close(null);
      close(fds[0]);
      close(fds[1]);
      close(serve_wake[0]);
      close(serve_wake[1]);
      signal(SIGCHLD, SIG_DFL);
      for (int i = 0; i < 3; i++) {
        struct sigaction old;
        if (sigaction(caught[i], NULL, &old) == 0 && old.sa_handler == serve_terminated) {
          signal(caught[i], SIG_DFL);
        }
      }
      serve_child = 0;
      sigprocmask(SIG_SETMASK, &mask, NULL);
      memcpy(index, text, sizeof text);
      args[0] = argv0;
      args[1] = index;
      args[2] = NULL;
      if (fresh != NULL) {
        execv(argv0, args);
        perror(argv0);
        _exit(127);
      }
      shiba_argc = 2;
      shiba_argv = args;
      shiba_rt_hash_reseed();
      return;
    }
    close(fds[0]);
    close(fds[1]);
    if (pid < 0) {
      sigprocmask(SIG_SETMASK, &mask, NULL);
      // The test did not run: `shibac test` starts it.
      if (write(0, "again\n", 6) != 6) {
        _exit(3);
      }
      continue;
    }
    setpgid(pid, pid);
    serve_child = pid;
    sigprocmask(SIG_SETMASK, &mask, NULL);
    siginfo_t info;
    for (;;) {
      int ended = serve_ended(pid, &info);
      if (ended > 0) {
        break;
      }
      if (ended < 0) {
        _exit(4);
      }
      // The parent sends nothing during a test, so a readable socket
      // is its death or exit: take the test down with this server.
      struct pollfd waits[2] = {{0, POLLIN, 0}, {serve_wake[0], POLLIN, 0}};
      if (poll(waits, 2, -1) < 0 && errno != EINTR) {
        _exit(4);
      }
      if (waits[0].revents != 0) {
        serve_end(pid);
        _exit(0);
      }
      char drain[64];
      while (read(serve_wake[0], drain, sizeof drain) > 0) {
      }
    }
    int status = info.si_status;
    if (info.si_code == CLD_EXITED) {
      status = (status & 0xff) << 8;
    } else if (info.si_code == CLD_DUMPED) {
      status |= 0x80;
    }
    // `shibac test` reads the output of what the test left for a while longer.
    if (kill(-pid, 0) == 0) {
      left = pid;
    } else {
      serve_end(pid);
    }
    char reply[32];
    int len = snprintf(reply, sizeof reply, "%d\n", status);
    if (write(0, reply, (size_t)len) != len) {
      _exit(5);
    }
  }
}

#endif

/// A generated test `main` calls this first, so only a test binary
/// serves; any other program reads `--shiba-fork-server` as an argument.
void shiba_rt_fork_server(void) {
#if !defined(__wasi__) && !defined(_WIN32)
  if (shiba_argc == 2 && strcmp(shiba_argv[1], "--shiba-fork-server") == 0) {
    serve(shiba_argv[0]);
  }
#endif
  // `shibac test` names a test by its index. Started any other way, a panic
  // exits with 101, as in Rust's harness.
  test_process = shiba_argc == 2 && shiba_argv[1][0] != 0 &&
                 shiba_argv[1][strspn(shiba_argv[1], "0123456789")] == 0;
}

/// The key every word is multiplied by, made from the seed. `SHIBA_HASH_SEED`
/// pins the seed.
uint64_t shiba_rt_hash_key(void) {
  uint64_t key = __atomic_load_n(&shiba_hash_key_value, __ATOMIC_RELAXED);
  if (key == 0) {
    // Threads that come here together find the same key.
    shiba_rt_hash_init();
    key = shiba_rt_hash_key_from(shiba_hash_seed_value);
    __atomic_store_n(&shiba_hash_key_value, key, __ATOMIC_RELAXED);
  }
  return key;
}

/// A 64x64 -> 128 multiply folded to 64 bits (the wyhash mixer).
static uint64_t shiba_mix(uint64_t a, uint64_t b) {
  __uint128_t product = (__uint128_t)a * b;
  return (uint64_t)product ^ (uint64_t)(product >> 64);
}

/// Fold the `len` bytes at `ptr` into `state`, eight at a time, keyed by `key`.
uint64_t shiba_rt_hash_bytes(uint64_t state, const unsigned char *ptr,
                             size_t len, uint64_t key) {
  // Times the key: a constant would cancel out against the bytes.
  uint64_t hash = state ^ ((uint64_t)len * key);
  size_t i = 0;
  for (; i + 8 <= len; i += 8) {
    uint64_t word;
    memcpy(&word, ptr + i, 8);
    hash = shiba_mix(hash ^ word, key);
  }
  if (i < len) {
    uint64_t word = 0;
    memcpy(&word, ptr + i, len - i);
    hash = shiba_mix(hash ^ word, key);
  }
  return hash;
}

// ---- files ------------------------------------------------------------------

/// Fill the 17 fields `std::fs::Metadata` reads: size, kind (1 file,
/// 2 directory, 3 other, 4 symbolic link, 5 FIFO, 6 socket, 7 block device,
/// 8 character device), the modification, access and
/// change times in seconds and nanoseconds, the mode bits, the device, inode,
/// link count, owner, group, block count, and the creation time in seconds and
/// nanoseconds (-1 in the nanoseconds field where the platform has none).
/// The kind of a `st_mode`: the numbers `shiba_rt_readdir` reports too
/// (1 file, 2 directory, 4 symbolic link, 5 FIFO, 6 socket, 7 block device,
/// 8 character device, 3 anything else).
static int shiba_mode_kind(mode_t mode) {
  return S_ISREG(mode) ? 1
         : S_ISDIR(mode) ? 2
         : S_ISLNK(mode) ? 4
         : S_ISFIFO(mode) ? 5
         : S_ISSOCK(mode) ? 6
         : S_ISBLK(mode) ? 7
         : S_ISCHR(mode) ? 8
                         : 3;
}

static void shiba_fill_stat(const struct stat *info, int64_t *out) {
  out[0] = (int64_t)info->st_size;
  out[1] = shiba_mode_kind(info->st_mode);
#ifdef __APPLE__
  out[2] = (int64_t)info->st_mtimespec.tv_sec;
  out[3] = (int64_t)info->st_mtimespec.tv_nsec;
  out[4] = (int64_t)info->st_atimespec.tv_sec;
  out[5] = (int64_t)info->st_atimespec.tv_nsec;
  out[6] = (int64_t)info->st_ctimespec.tv_sec;
  out[7] = (int64_t)info->st_ctimespec.tv_nsec;
  out[15] = (int64_t)info->st_birthtimespec.tv_sec;
  out[16] = (int64_t)info->st_birthtimespec.tv_nsec;
#elif defined(_WIN32)
  out[2] = (int64_t)info->st_mtim.tv_sec;
  out[3] = (int64_t)info->st_mtim.tv_nsec;
  out[4] = (int64_t)info->st_atim.tv_sec;
  out[5] = (int64_t)info->st_atim.tv_nsec;
  out[6] = (int64_t)info->st_ctim.tv_sec;
  out[7] = (int64_t)info->st_ctim.tv_nsec;
  out[15] = (int64_t)info->st_birthtim.tv_sec;
  out[16] = (int64_t)info->st_birthtim.tv_nsec;
#else
  out[2] = (int64_t)info->st_mtim.tv_sec;
  out[3] = (int64_t)info->st_mtim.tv_nsec;
  out[4] = (int64_t)info->st_atim.tv_sec;
  out[5] = (int64_t)info->st_atim.tv_nsec;
  out[6] = (int64_t)info->st_ctim.tv_sec;
  out[7] = (int64_t)info->st_ctim.tv_nsec;
  out[15] = 0;
  out[16] = -1;
#endif
  out[8] = (int64_t)info->st_mode;
  out[9] = (int64_t)info->st_dev;
  out[10] = (int64_t)info->st_ino;
  out[11] = (int64_t)info->st_nlink;
  out[12] = (int64_t)info->st_uid;
  out[13] = (int64_t)info->st_gid;
  out[14] = (int64_t)info->st_blocks;
}

/// Fill `out` with the fields of `path`'s metadata, following a symbolic link
/// when `follow` is 1. Returns 0, or `-errno`.
int shiba_rt_stat(const char *path, size_t len, int follow, int64_t *out) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  struct stat info;
  int rc = follow ? stat(name, &info) : lstat(name, &info);
  SHIBA_PATH_FREE(name);
  if (rc != 0) {
    return -errno;
  }
  shiba_fill_stat(&info, out);
  return 0;
}

/// Whether the current user may access `path` with `mode`, as `access(2)`
/// takes it: 1 execute, 2 write, 4 read. Returns 0, or `-errno`.
int shiba_rt_access(const char *path, size_t len, int mode) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  int rc = access(name, mode);
  SHIBA_PATH_FREE(name);
  return rc == 0 ? 0 : -errno;
}

/// Fill `out` with the fields of `fd`'s metadata. Returns 0, or `-errno`.
int shiba_rt_fstat(int fd, int64_t *out) {
  struct stat info;
  if (fstat(fd, &info) != 0) {
    return -errno;
  }
  shiba_fill_stat(&info, out);
  return 0;
}

/// Create a symbolic link at `to` that names `from`. Returns 0, or `-errno`.
int shiba_rt_symlink(const char *from, size_t from_len, const char *to,
                     size_t to_len) {
  SHIBA_PATH(target, from, from_len);
  SHIBA_PATH(name, to, to_len);
  if (target == NULL || name == NULL) {
    SHIBA_PATH_FREE(target);
    SHIBA_PATH_FREE(name);
    return -shiba_rt_path_error;
  }
  int rc = symlink(target, name);
  SHIBA_PATH_FREE(target);
  SHIBA_PATH_FREE(name);
  return rc == 0 ? 0 : -errno;
}

/// Create the directory `path` with `mode`. Returns 0, or `-errno`.
int shiba_rt_mkdir(const char *path, size_t len, int mode) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  int rc = mkdir(name, (mode_t)mode);
  SHIBA_PATH_FREE(name);
  return rc == 0 ? 0 : -errno;
}

/// The absolute path of `path` with every link and `.`/`..` resolved, into
/// `out` (at most `cap` bytes): its length, or `-errno` (`-ENAMETOOLONG` when
/// `cap` is too small).
int shiba_rt_realpath(const char *path, size_t len, char *out, size_t cap) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  char *resolved = realpath(name, NULL);
  SHIBA_PATH_FREE(name);
  if (resolved == NULL) {
    return -errno;
  }
  size_t n = strlen(resolved);
  if (n > cap) {
    free(resolved);
    return -ENAMETOOLONG;
  }
  memcpy(out, resolved, n);
  free(resolved);
  return (int)n;
}

/// The text of the symbolic link `path` into `out` (at most `cap` bytes): its
/// length, or `-errno` (`-ENAMETOOLONG` when `cap` is too small).
int shiba_rt_readlink(const char *path, size_t len, char *out, size_t cap) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  ssize_t n = readlink(name, out, cap);
  SHIBA_PATH_FREE(name);
  if (n < 0) {
    return -errno;
  }
  // A full buffer may be a cut-off target.
  return (size_t)n >= cap ? -ENAMETOOLONG : (int)n;
}

/// Make `to` a second name for `from`. Returns 0, or `-errno`.
int shiba_rt_link(const char *from, size_t from_len, const char *to,
                  size_t to_len) {
  SHIBA_PATH(a, from, from_len);
  SHIBA_PATH(b, to, to_len);
  if (a == NULL || b == NULL) {
    SHIBA_PATH_FREE(a);
    SHIBA_PATH_FREE(b);
    return -shiba_rt_path_error;
  }
  int rc = link(a, b);
  SHIBA_PATH_FREE(a);
  SHIBA_PATH_FREE(b);
  return rc == 0 ? 0 : -errno;
}

/// Set the permission bits of `path`. Returns 0, or `-errno`.
int shiba_rt_chmod(const char *path, size_t len, int mode) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  int rc = chmod(name, (mode_t)mode);
  SHIBA_PATH_FREE(name);
  return rc == 0 ? 0 : -errno;
}

/// Set the permission bits of the open file `fd`. Returns 0, or `-errno`.
int shiba_rt_fchmod(int fd, int mode) { return fchmod(fd, (mode_t)mode) == 0 ? 0 : -errno; }

/// Set `path`'s times. `atime_ns == -1` leaves the access time alone; `follow`
/// says whether a symbolic link at the end is followed.
int shiba_rt_utimens(const char *path, size_t len, int64_t atime_s,
                     int64_t atime_ns, int64_t mtime_s, int64_t mtime_ns,
                     int follow) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  struct timespec times[2];
  times[0].tv_sec = (time_t)atime_s;
  times[0].tv_nsec = atime_ns == -1 ? UTIME_OMIT : (long)atime_ns;
  times[1].tv_sec = (time_t)mtime_s;
  times[1].tv_nsec = (long)mtime_ns;
  int rc = utimensat(AT_FDCWD, name, times, follow ? 0 : AT_SYMLINK_NOFOLLOW);
  SHIBA_PATH_FREE(name);
  return rc == 0 ? 0 : -errno;
}

/// Set the times of the open file `fd`; nanoseconds of -1 leave that time
/// alone. Returns 0, or `-errno`.
int shiba_rt_futimens(int fd, int64_t atime_s, int64_t atime_ns, int64_t mtime_s,
                      int64_t mtime_ns) {
  struct timespec times[2];
  times[0].tv_sec = (time_t)atime_s;
  times[0].tv_nsec = atime_ns == -1 ? UTIME_OMIT : (long)atime_ns;
  times[1].tv_sec = (time_t)mtime_s;
  times[1].tv_nsec = mtime_ns == -1 ? UTIME_OMIT : (long)mtime_ns;
  return futimens(fd, times) == 0 ? 0 : -errno;
}

/// `rename_noreplace` where the platform cannot: `link` refuses an existing
/// `to`; a directory source is `-ENOTSUP`.
static int shiba_rt_link_rename(const char *a, const char *b) {
  struct stat info;
  if (lstat(a, &info) != 0) {
    return -errno;
  }
  if (S_ISDIR(info.st_mode)) {
    return -ENOTSUP;
  }
  if (link(a, b) != 0) {
    return -errno;
  }
  if (unlink(a) != 0) {
    int code = errno;
    unlink(b);
    return -code;
  }
  return 0;
}

/// Rename `from` to `to`, refusing to replace an existing `to`. Returns 0, or
/// `-errno` (`-EEXIST` when `to` is taken).
int shiba_rt_rename_noreplace(const char *from, size_t from_len, const char *to,
                              size_t to_len) {
  SHIBA_PATH(a, from, from_len);
  SHIBA_PATH(b, to, to_len);
  if (a == NULL || b == NULL) {
    SHIBA_PATH_FREE(a);
    SHIBA_PATH_FREE(b);
    return -shiba_rt_path_error;
  }
  int rc;
  int fallback = 0;
#if defined(__APPLE__)
  rc = renamex_np(a, b, RENAME_EXCL);
  fallback = rc != 0 && (errno == ENOTSUP || errno == EINVAL);
#elif defined(__wasi__)
  rc = -1;
  errno = ENOTSUP;
  fallback = 1;
#elif defined(_WIN32)
  // `MoveFileEx` without `MOVEFILE_REPLACE_EXISTING` refuses a taken name.
  rc = shiba_win_rename_noreplace(a, b);
#else
  rc = (int)syscall(SYS_renameat2, AT_FDCWD, a, AT_FDCWD, b, RENAME_NOREPLACE);
  if (rc != 0 && errno == ENOSYS) {
    fallback = 1;
  } else if (rc != 0 && errno == EINVAL) {
    // The file system lacks the flag, unless a directory moves into itself.
    struct stat info;
    fallback = fstatat(AT_FDCWD, a, &info, AT_SYMLINK_NOFOLLOW) == 0 &&
               !S_ISDIR(info.st_mode);
    errno = EINVAL;
  }
#endif
  int code = rc == 0 ? 0 : -errno;
  if (fallback) {
    code = shiba_rt_link_rename(a, b);
  }
  SHIBA_PATH_FREE(a);
  SHIBA_PATH_FREE(b);
  return code;
}

/// Copy `from` to `to`, replacing what `to` held and giving it `from`'s
/// permission bits: the bytes copied, or `-errno`.
int64_t shiba_rt_copy(const char *from, size_t from_len, const char *to,
                      size_t to_len) {
  SHIBA_PATH(a, from, from_len);
  SHIBA_PATH(b, to, to_len);
  if (a == NULL || b == NULL) {
    SHIBA_PATH_FREE(a);
    SHIBA_PATH_FREE(b);
    return -shiba_rt_path_error;
  }
  int source = open(a, O_RDONLY | O_CLOEXEC);
  if (source < 0) {
    int code = errno;
    SHIBA_PATH_FREE(a);
    SHIBA_PATH_FREE(b);
    return -code;
  }
  struct stat info;
  int known = fstat(source, &info) == 0;
  int target = open(b, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC,
                    known ? (info.st_mode & 07777) : 0666);
  if (target < 0) {
    int code = errno;
    close(source);
    SHIBA_PATH_FREE(a);
    SHIBA_PATH_FREE(b);
    return -code;
  }
  int64_t total = 0;
  int code = 0;
  int done = 0;
#if defined(__APPLE__)
  if (fcopyfile(source, target, NULL, COPYFILE_DATA) == 0) {
    struct stat out;
    total = fstat(target, &out) == 0 ? (int64_t)out.st_size : 0;
    done = 1;
  }
#elif defined(__linux__) && defined(SYS_copy_file_range)
  // Through `syscall`: glibc before 2.27 has no wrapper.
  for (;;) {
    ssize_t got = (ssize_t)syscall(SYS_copy_file_range, source, NULL, target,
                                   NULL, (size_t)1 << 30, 0);
    if (got > 0) {
      total += got;
      continue;
    }
    if (got == 0) {
      done = 1;
    } else if (errno == EINTR) {
      continue;
    } else if (errno != EXDEV && errno != ENOSYS && errno != EINVAL &&
               errno != EOPNOTSUPP) {
      code = -errno;
      done = 1;
    }
    // Otherwise read/write carries on from the offsets reached.
    break;
  }
#endif
  char *buffer = done ? NULL : malloc(65536);
  if (!done && buffer == NULL) {
    code = -ENOMEM;
    done = 1;
  }
  while (!done) {
    ssize_t got = read(source, buffer, 65536);
    if (got < 0) {
      if (errno == EINTR) {
        continue;
      }
      code = -errno;
      break;
    }
    if (got == 0) {
      break;
    }
    ssize_t put = 0;
    while (put < got) {
      ssize_t step = write(target, buffer + put, (size_t)(got - put));
      if (step < 0) {
        if (errno == EINTR) {
          continue;
        }
        code = -errno;
        break;
      }
      put += step;
    }
    if (code != 0) {
      break;
    }
    total += got;
  }
  free(buffer);
  // `open` set the mode on a new file unless the umask cut it, and left an
  // existing file's alone.
  struct stat now;
  if (code == 0 && known &&
      (fstat(target, &now) != 0 || (now.st_mode & 07777) != (info.st_mode & 07777))) {
    fchmod(target, info.st_mode & 07777);
  }
  close(source);
  close(target);
  SHIBA_PATH_FREE(a);
  SHIBA_PATH_FREE(b);
  return code != 0 ? code : total;
}

/// Fill `out` with the space on `path`'s file system: available to this user,
/// total, and free. Returns 0, or `-errno`.
int shiba_rt_statvfs(const char *path, size_t len, uint64_t *out) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
#ifdef __wasi__
  SHIBA_PATH_FREE(name);
  (void)out;
  return -ENOTSUP;
#else
  struct statvfs info;
  int rc = statvfs(name, &info);
  SHIBA_PATH_FREE(name);
  if (rc != 0) {
    return -errno;
  }
  out[0] = (uint64_t)info.f_bavail * (uint64_t)info.f_frsize;
  out[1] = (uint64_t)info.f_blocks * (uint64_t)info.f_frsize;
  out[2] = (uint64_t)info.f_bfree * (uint64_t)info.f_frsize;
  return 0;
#endif
}

/// Remove the file `path`. Returns 0, or `-errno`.
int shiba_rt_unlink(const char *path, size_t len) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  int rc = unlink(name);
  SHIBA_PATH_FREE(name);
  return rc == 0 ? 0 : -errno;
}

/// Remove the empty directory `path`. Returns 0, or `-errno`.
int shiba_rt_rmdir(const char *path, size_t len) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  int rc = rmdir(name);
  SHIBA_PATH_FREE(name);
  return rc == 0 ? 0 : -errno;
}

/// Rename `from` to `to`. Returns 0, or `-errno`.
int shiba_rt_rename(const char *from, size_t from_len, const char *to,
                    size_t to_len) {
  SHIBA_PATH(a, from, from_len);
  SHIBA_PATH(b, to, to_len);
  if (a == NULL || b == NULL) {
    SHIBA_PATH_FREE(a);
    SHIBA_PATH_FREE(b);
    return -shiba_rt_path_error;
  }
  int rc = rename(a, b);
  SHIBA_PATH_FREE(a);
  SHIBA_PATH_FREE(b);
  return rc == 0 ? 0 : -errno;
}

/// Open the directory `path` for reading, or NULL with `*err` set.
void *shiba_rt_opendir(const char *path, size_t len, int *err) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    *err = shiba_rt_path_error;
    return NULL;
  }
  DIR *dir = opendir(name);
  SHIBA_PATH_FREE(name);
  if (dir == NULL) {
    *err = errno;
    return NULL;
  }
  *err = 0;
  return dir;
}

/// The kind `shiba_rt_readdir` reports for one entry.
static int entry_kind(unsigned char type) {
  switch (type) {
#ifdef DT_REG
  case DT_REG:
    return 1;
  case DT_DIR:
    return 2;
  case DT_LNK:
    return 4;
  case DT_FIFO:
    return 5;
  case DT_SOCK:
    return 6;
  case DT_BLK:
    return 7;
  case DT_CHR:
    return 8;
#endif
  default:
    return type == DT_UNKNOWN ? 0 : 3;
  }
}

/// The next name that is neither `.` nor `..`, with its length in `*len` and
/// its kind in `*kind` (0 when the directory does not say); it lives until the
/// next call. NULL at the end, or with `*err` set on an error.
const char *shiba_rt_readdir(void *handle, size_t *len, int *kind, int *err) {
  DIR *dir = (DIR *)handle;
  for (;;) {
    errno = 0;
    struct dirent *entry = readdir(dir);
    if (entry == NULL) {
      *err = errno;
      return NULL;
    }
    const char *name = entry->d_name;
    if (name[0] == '.' && (name[1] == 0 || (name[1] == '.' && name[2] == 0))) {
      continue;
    }
    *len = strlen(name);
    *kind = entry_kind(entry->d_type);
    *err = 0;
    return name;
  }
}

/// Close a handle `shiba_rt_opendir` returned.
void shiba_rt_closedir(void *handle) { closedir((DIR *)handle); }

// ---- environment ------------------------------------------------------------

/// Copy the value of `name` into `out` (`cap` bytes, no NUL). Returns its
/// length (maybe over `cap`: then only `cap` bytes were copied), or -1 when
/// unset.
int64_t shiba_rt_env_get(const char *name, uint8_t *out, size_t cap) {
  pthread_rwlock_rdlock(&shiba_env_lock);
#ifdef _WIN32
  // UTF-8 in and out, from the process's own block (`getenv` is code-page text).
  int64_t len = (int64_t)shiba_win_getenv(name, out, cap);
#else
  const char *value = getenv(name);
  int64_t len = -1;
  if (value != NULL) {
    len = (int64_t)strlen(value);
    memcpy(out, value, (size_t)len < cap ? (size_t)len : cap);
  }
#endif
  pthread_rwlock_unlock(&shiba_env_lock);
  return len;
}

/// `setenv` under the write lock. Returns 0, or `-errno`.
int shiba_rt_env_set(const char *name, const char *value) {
  pthread_rwlock_wrlock(&shiba_env_lock);
  int rc = setenv(name, value, 1) == 0 ? 0 : -errno;
  pthread_rwlock_unlock(&shiba_env_lock);
  return rc;
}

/// `unsetenv` under the write lock. Returns 0, or `-errno`.
int shiba_rt_env_unset(const char *name) {
  pthread_rwlock_wrlock(&shiba_env_lock);
  int rc = unsetenv(name) == 0 ? 0 : -errno;
  pthread_rwlock_unlock(&shiba_env_lock);
  return rc;
}

/// A snapshot of the environment: every `NAME=VALUE` entry, each followed by
/// a NUL, copied into `out` (`cap` bytes) when they all fit. Returns the
/// total size, so a caller that got more than `cap` retries with that.
size_t shiba_rt_env_snapshot(uint8_t *out, size_t cap) {
  pthread_rwlock_rdlock(&shiba_env_lock);
  size_t total = 0;
#ifdef _WIN32
  char *block = shiba_win_environ(&total);
  if (block != NULL) {
    if (total <= cap) {
      memcpy(out, block, total);
    }
    free(block);
  }
#else
  for (char **at = environ; *at != NULL; at++) {
    size_t len = strlen(*at) + 1;
    if (total + len <= cap) {
      memcpy(out + total, *at, len);
    }
    total += len;
  }
#endif
  pthread_rwlock_unlock(&shiba_env_lock);
  return total;
}

/// The current working directory into `out`, which holds `cap` bytes; its
/// length, or `-errno`.
int shiba_rt_getcwd(char *out, size_t cap) {
  if (getcwd(out, cap) == NULL) {
    return -errno;
  }
  return (int)strlen(out);
}

/// Make the `len`-byte path `path` the working directory. Returns 0, or
/// `-errno`.
int shiba_rt_chdir(const char *path, size_t len) {
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  int rc = chdir(name);
  SHIBA_PATH_FREE(name);
  return rc == 0 ? 0 : -errno;
}

/// The host name into `out` (`cap` bytes): its length, or `-errno`.
int shiba_rt_hostname(char *out, size_t cap) {
#ifdef __wasi__
  (void)out;
  (void)cap;
  static const char unsupported[] = "hostname is not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#else
  if (!out || cap == 0) {
    return -EINVAL;
  }
  if (gethostname(out, cap) != 0) {
    return -errno;
  }
  out[cap - 1] = 0;
  return (int)strlen(out);
#endif
}

/// Whether `fd` is a terminal: 1 or 0.
int shiba_rt_isatty(int fd) { return isatty(fd) ? 1 : 0; }

/// The id of the user `name` names, into `*out`: 0 on success, 1 when there
/// is no such user, or `-errno`.
int shiba_rt_user_id(const char *name, size_t len, uint32_t *out) {
#ifdef __wasi__
  (void)name;
  (void)len;
  (void)out;
  static const char unsupported[] = "user ids are not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#else
  SHIBA_PATH(text, name, len);
  if (text == NULL) {
    return -shiba_rt_path_error;
  }
  struct passwd entry;
  struct passwd *found = NULL;
  char buffer[4096];
  int rc = getpwnam_r(text, &entry, buffer, sizeof buffer, &found);
  SHIBA_PATH_FREE(text);
  if (rc != 0) {
    return -rc;
  }
  if (found == NULL) {
    return 1;
  }
  *out = (uint32_t)found->pw_uid;
  return 0;
#endif
}

/// The id of the group `name` names, into `*out`: 0 on success, 1 when there
/// is no such group, or `-errno`.
int shiba_rt_group_id(const char *name, size_t len, uint32_t *out) {
#ifdef __wasi__
  (void)name;
  (void)len;
  (void)out;
  static const char unsupported[] = "group ids are not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#else
  SHIBA_PATH(text, name, len);
  if (text == NULL) {
    return -shiba_rt_path_error;
  }
  struct group entry;
  struct group *found = NULL;
  char buffer[4096];
  int rc = getgrnam_r(text, &entry, buffer, sizeof buffer, &found);
  SHIBA_PATH_FREE(text);
  if (rc != 0) {
    return -rc;
  }
  if (found == NULL) {
    return 1;
  }
  *out = (uint32_t)found->gr_gid;
  return 0;
#endif
}

/// The running executable's absolute path into `out` (`cap` bytes): its
/// length, or `-errno`.
int shiba_rt_current_exe(char *out, size_t cap) {
#ifdef __wasi__
  (void)out;
  (void)cap;
  static const char unsupported[] = "current_exe is not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#elif defined(__APPLE__)
  char raw[PATH_MAX * 2];
  uint32_t size = (uint32_t)sizeof raw;
  if (_NSGetExecutablePath(raw, &size) != 0) {
    return -ENAMETOOLONG;
  }
  char resolved[PATH_MAX];
  if (realpath(raw, resolved) == NULL) {
    return -errno;
  }
  size_t length = strlen(resolved);
  if (length >= cap) {
    return -ENAMETOOLONG;
  }
  memcpy(out, resolved, length + 1);
  return (int)length;
#elif defined(_WIN32)
  if (cap == 0) {
    return -EINVAL;
  }
  int length = shiba_win_current_exe(out, cap);
  return length < 0 ? -errno : length;
#else
  if (cap == 0) {
    return -EINVAL;
  }
  ssize_t length = readlink("/proc/self/exe", out, cap - 1);
  if (length < 0) {
    return -errno;
  }
  if ((size_t)length >= cap - 1) {
    return -ENAMETOOLONG;
  }
  out[length] = 0;
  return (int)length;
#endif
}

/// Set the file-creation mask to `mask`; the old mask.
int shiba_rt_umask(int mask) {
#ifdef __wasi__
  (void)mask;
  static const char unsupported[] = "umask is not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#else
  return (int)umask((mode_t)mask);
#endif
}

/// `flock` on `fd`; `op` 0 exclusive, 1 try exclusive, 2 unlock, 3 shared.
/// Returns 0, or `-errno` (`-EWOULDBLOCK` when a try finds it held).
int shiba_rt_flock(int fd, int op) {
#ifdef __wasi__
  (void)fd;
  (void)op;
  static const char unsupported[] = "file locks are not supported on wasm32-wasip1";
  shiba_rt_panic("P0007", unsupported, sizeof unsupported - 1, "", 0, 0);
#else
  static const int flags[] = {LOCK_EX, LOCK_EX | LOCK_NB, LOCK_UN, LOCK_SH};
  if (op < 0 || op > 3) {
    return -EINVAL;
  }
  int rc;
  SHIBA_BLOCKING(do {
    rc = flock(fd, flags[op]);
  } while (rc != 0 && errno == EINTR));
  return rc == 0 ? 0 : -errno;
#endif
}

/* ---- std Dir (openat) ---- */

/// Open the directory `path`, following a symbolic link at its end, always
/// close-on-exec. Returns the descriptor, or `-errno`.
int shiba_rt_open_dir(const char *path, size_t len) {
#if defined(__wasi__) || !defined(O_DIRECTORY)
  // wasi's `O_DIRECTORY` is ignored, so a regular file would open as one.
  (void)path;
  (void)len;
  return -ENOTSUP;
#else
  SHIBA_PATH(name, path, len);
  if (name == NULL) {
    return -shiba_rt_path_error;
  }
  int fd;
  do {
    fd = open(name, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
  } while (fd < 0 && errno == EINTR);
  // `errno` is read before `free`, which may set its own.
  int saved = fd < 0 ? errno : 0;
  SHIBA_PATH_FREE(name);
  return fd < 0 ? -saved : fd;
#endif
}

/// Open the entry `name` of the directory `dirfd` as a directory, refusing a
/// symbolic link at it. Returns the descriptor, or `-errno` (`-ELOOP` for a
/// link, `-ENOTDIR` for anything else that is not a directory, `-ENOTSUP`
/// where `O_NOFOLLOW` cannot refuse one).
int shiba_rt_openat_dir(int dirfd, const char *name, size_t len) {
#if defined(__wasi__) || !defined(O_NOFOLLOW)
  (void)dirfd;
  (void)name;
  (void)len;
  return -ENOTSUP;
#else
  SHIBA_PATH(text, name, len);
  if (text == NULL) {
    return -shiba_rt_path_error;
  }
  // Not `O_DIRECTORY`: macOS answers `ENOTDIR` for `O_DIRECTORY|O_NOFOLLOW` on
  // a link, where a guard needs `ELOOP`. `O_NONBLOCK` keeps a FIFO from
  // blocking the open, and the type is then checked on the descriptor itself.
  int fd;
  do {
    fd = openat(dirfd, text, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK);
  } while (fd < 0 && errno == EINTR);
  int saved = fd < 0 ? errno : 0;
  SHIBA_PATH_FREE(text);
  if (fd < 0) {
    return -saved;
  }
  struct stat info;
  if (fstat(fd, &info) != 0) {
    saved = errno;
    close(fd);
    return -saved;
  }
  if (!S_ISDIR(info.st_mode)) {
    close(fd);
    return -ENOTDIR;
  }
  return fd;
#endif
}

/// Open the entry `name` of the directory `dirfd` read-only, refusing a
/// symbolic link at it. Returns the descriptor, or `-errno` (`-ELOOP` for a
/// link, `-ENOTSUP` where `O_NOFOLLOW` cannot refuse one).
int shiba_rt_openat_file(int dirfd, const char *name, size_t len) {
#if defined(__wasi__) || !defined(O_NOFOLLOW)
  (void)dirfd;
  (void)name;
  (void)len;
  return -ENOTSUP;
#else
  SHIBA_PATH(text, name, len);
  if (text == NULL) {
    return -shiba_rt_path_error;
  }
  int fd;
  do {
    fd = openat(dirfd, text, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
  } while (fd < 0 && errno == EINTR);
  int saved = fd < 0 ? errno : 0;
  SHIBA_PATH_FREE(text);
  return fd < 0 ? -saved : fd;
#endif
}

/* ---- dirfd ---- */
/* A child created, renamed or opened with options by name relative
   to an open directory, so a guard's pinned descriptor is the only path
   resolution. */
int shiba_rt_createat(int dirfd, const char *name, size_t len, int mode, int create_new) {
#if defined(__wasi__) || !defined(O_NOFOLLOW)
  (void)dirfd;
  (void)name;
  (void)len;
  (void)mode;
  (void)create_new;
  return -ENOTSUP;
#else
  SHIBA_PATH(text, name, len);
  if (text == NULL) {
    return -shiba_rt_path_error;
  }
  int how = O_CREAT | O_NOFOLLOW | O_CLOEXEC | O_WRONLY;
  if (create_new) {
    how |= O_EXCL;
  }
  int fd;
  do {
    fd = openat(dirfd, text, how, (mode_t)mode);
  } while (fd < 0 && errno == EINTR);
  int saved = fd < 0 ? errno : 0;
  SHIBA_PATH_FREE(text);
  return fd < 0 ? -saved : fd;
#endif
}

int shiba_rt_renameat(int from_dirfd, const char *from, size_t from_len, int to_dirfd,
                      const char *to, size_t to_len) {
#if defined(__wasi__) || defined(_WIN32)
  (void)from_dirfd;
  (void)from;
  (void)from_len;
  (void)to_dirfd;
  (void)to;
  (void)to_len;
  return -ENOTSUP;
#else
  SHIBA_PATH(old_name, from, from_len);
  if (old_name == NULL) {
    return -shiba_rt_path_error;
  }
  SHIBA_PATH(new_name, to, to_len);
  if (new_name == NULL) {
    SHIBA_PATH_FREE(old_name);
    return -shiba_rt_path_error;
  }
  int code;
  do {
    code = renameat(from_dirfd, old_name, to_dirfd, new_name);
  } while (code != 0 && errno == EINTR);
  int saved = code != 0 ? errno : 0;
  SHIBA_PATH_FREE(old_name);
  SHIBA_PATH_FREE(new_name);
  return code != 0 ? -saved : 0;
#endif
}

/// Open the entry `name` of `dirfd` with the `FLAG_` bits of `shiba_rt_open`.
/// `regular_only` opens with `O_NONBLOCK` (so a FIFO cannot block the open),
/// checks `S_IFREG` on the descriptor and then clears the flag.
int shiba_rt_openat_opts(int dirfd, const char *name, size_t len, int flags, int mode,
                         int regular_only) {
#if defined(__wasi__) || defined(_WIN32)
  (void)dirfd;
  (void)name;
  (void)len;
  (void)flags;
  (void)mode;
  (void)regular_only;
  return -ENOTSUP;
#else
  SHIBA_PATH(text, name, len);
  if (text == NULL) {
    return -shiba_rt_path_error;
  }
  int writing = (flags & 2) != 0 || (flags & 16) != 0;
  int how = O_CLOEXEC;
  if ((flags & 1) != 0 && writing) {
    how |= O_RDWR;
  } else if (writing) {
    how |= O_WRONLY;
  } else {
    how |= O_RDONLY;
  }
  if ((flags & 4) != 0) {
    how |= O_CREAT;
  }
  if ((flags & 8) != 0) {
    how |= O_TRUNC;
  }
  if ((flags & 16) != 0) {
    how |= O_APPEND;
  }
  if ((flags & 32) != 0) {
    how |= O_CREAT | O_EXCL;
  }
#ifdef O_NOFOLLOW
  if ((flags & 64) != 0) {
    how |= O_NOFOLLOW;
  }
#endif
  if ((flags & 128) != 0 || regular_only) {
    how |= O_NONBLOCK;
  }
  int fd;
  do {
    fd = openat(dirfd, text, how, (mode_t)mode);
  } while (fd < 0 && errno == EINTR);
  int saved = fd < 0 ? errno : 0;
  SHIBA_PATH_FREE(text);
  if (fd < 0) {
    return -saved;
  }
  if (regular_only) {
    struct stat info;
    if (fstat(fd, &info) != 0) {
      saved = errno;
      close(fd);
      return -saved;
    }
    if (!S_ISREG(info.st_mode)) {
      close(fd);
      return -ENOTDIR;
    }
    int current = fcntl(fd, F_GETFL);
    if (current >= 0) {
      (void)fcntl(fd, F_SETFL, current & ~O_NONBLOCK);
    }
  }
  return fd;
#endif
}

/// `unlinkat`: remove the entry `name` of `dirfd`, as a directory when `dir`.
/// Returns 0, or `-errno`.
int shiba_rt_unlinkat(int dirfd, const char *name, size_t len, int dir) {
#if defined(__wasi__) || !defined(AT_REMOVEDIR)
  (void)dirfd;
  (void)name;
  (void)len;
  (void)dir;
  return -ENOTSUP;
#else
  SHIBA_PATH(text, name, len);
  if (text == NULL) {
    return -shiba_rt_path_error;
  }
  int code;
  do {
    code = unlinkat(dirfd, text, dir ? AT_REMOVEDIR : 0);
  } while (code != 0 && errno == EINTR);
  int saved = code != 0 ? errno : 0;
  SHIBA_PATH_FREE(text);
  return code != 0 ? -saved : 0;
#endif
}

/// Read the entries of the open directory `fd`, which this takes ownership of:
/// closing the handle closes `fd`. NULL with `*err` set on failure, having
/// closed `fd` itself.
void *shiba_rt_fdopendir(int fd, int *err) {
#if defined(__wasi__) || defined(_WIN32)
  (void)fd;
  *err = ENOTSUP;
  return NULL;
#else
  DIR *dir = fdopendir(fd);
  if (dir == NULL) {
    *err = errno;
    close(fd);
    return NULL;
  }
  rewinddir(dir);
  *err = 0;
  return dir;
#endif
}

/// The descriptor a `shiba_rt_fdopendir` handle reads through, so a caller can
/// name entries beside them without a second descriptor per level.
int shiba_rt_dirfd(void *handle) {
#if defined(__wasi__) || defined(_WIN32)
  (void)handle;
  return -ENOTSUP;
#else
  return dirfd((DIR *)handle);
#endif
}

/// The kind of the entry `name` of `dirfd`, not following a symbolic link at
/// it: the numbers `shiba_rt_readdir` reports, or `-errno`.
int shiba_rt_fstatat_kind(int dirfd, const char *name, size_t len) {
#if defined(__wasi__) || defined(_WIN32) || !defined(AT_SYMLINK_NOFOLLOW)
  (void)dirfd;
  (void)name;
  (void)len;
  return -ENOTSUP;
#else
  SHIBA_PATH(text, name, len);
  if (text == NULL) {
    return -shiba_rt_path_error;
  }
  struct stat info;
  int code;
  do {
    code = fstatat(dirfd, text, &info, AT_SYMLINK_NOFOLLOW);
  } while (code != 0 && errno == EINTR);
  int saved = code != 0 ? errno : 0;
  SHIBA_PATH_FREE(text);
  if (code != 0) {
    return -saved;
  }
  return shiba_mode_kind(info.st_mode);
#endif
}

#ifndef _WIN32
/// `fs::remove_dir_all` by handle: Windows only (win/rmtree.c); 1 here, so
/// std takes its descriptor walk.
int shiba_rt_remove_tree(const char *path, size_t len) {
  (void)path;
  (void)len;
  return 1;
}
#endif
/* ---- end ---- */

/* ---- stack overflow ---- */
/* Rust's report of a stack overflow. Each thread notes its guard range
   and gets an alternate signal stack; a SIGSEGV/SIGBUS inside the range
   prints the thread's name and aborts, any other fault gets the default
   action back and re-faults. */
#if !defined(__wasi__) && (defined(__linux__) || defined(__APPLE__))
static __thread uintptr_t shiba_guard_lo = 0;
static __thread uintptr_t shiba_guard_hi = 0;
static __thread int shiba_guard_main = 0;
static __thread char *shiba_altstack = NULL;
static __thread size_t shiba_altstack_len = 0;
/// Set by `main` before any thread starts: the handler is ours.
static int shiba_overflow_on = 0;
static size_t shiba_overflow_page = 4096;

static void shiba_overflow_say(const char *text) {
  size_t len = strlen(text);
  while (len > 0) {
    ssize_t step = write(2, text, len);
    if (step <= 0) {
      return;
    }
    text += step;
    len -= (size_t)step;
  }
}

static void shiba_overflow_handler(int sig, siginfo_t *info, void *context) {
  (void)context;
  uintptr_t addr = (uintptr_t)info->si_addr;
  if (shiba_guard_hi != 0 && addr >= shiba_guard_lo && addr < shiba_guard_hi) {
    shiba_overflow_say(shiba_guard_main
                           ? "\nthread 'main' has overflowed its stack\n"
                           : "\nthread '<unnamed>' has overflowed its stack\n");
    shiba_overflow_say("fatal runtime error: stack overflow\n");
    abort();
  }
  // Not an overflow: returning re-runs the fault under the default action.
  struct sigaction action;
  memset(&action, 0, sizeof action);
  action.sa_handler = SIG_DFL;
  sigemptyset(&action.sa_mask);
  sigaction(sig, &action, NULL);
}

/// This thread's guard range: below its stack's low end, and a guard size
/// above it (glibc before 2.27 counted the guard inside the stack). At least
/// 64 KiB below, so a large frame that skips the guard page still matches.
static void shiba_overflow_guard(void) {
  uintptr_t low = 0;
  size_t guard = shiba_overflow_page;
#if defined(__APPLE__)
  pthread_t self = pthread_self();
  low = (uintptr_t)pthread_get_stackaddr_np(self) - pthread_get_stacksize_np(self);
#else
  pthread_attr_t attr;
  if (pthread_getattr_np(pthread_self(), &attr) != 0) {
    return;
  }
  void *addr = NULL;
  size_t size = 0;
  size_t extra = 0;
  if (pthread_attr_getstack(&attr, &addr, &size) == 0) {
    low = (uintptr_t)addr;
  }
  if (pthread_attr_getguardsize(&attr, &extra) == 0 && extra > guard) {
    guard = extra;
  }
  pthread_attr_destroy(&attr);
#endif
  if (low == 0) {
    return;
  }
  size_t below = guard < 65536 ? 65536 : guard;
  shiba_guard_lo = low > below ? low - below : 0;
  shiba_guard_hi = low + guard;
}

/// An alternate signal stack with a guard page, unless one is already set.
static void shiba_overflow_altstack(void) {
  stack_t old;
  if (sigaltstack(NULL, &old) == 0 && (old.ss_flags & SS_DISABLE) == 0) {
    return;
  }
  size_t len = 65536;
  if ((size_t)SIGSTKSZ > len) {
    len = (size_t)SIGSTKSZ;
  }
  size_t total = shiba_overflow_page + len;
  char *base = mmap(NULL, total, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON,
                    -1, 0);
  if (base == MAP_FAILED) {
    return;
  }
  mprotect(base, shiba_overflow_page, PROT_NONE);
  stack_t stack;
  memset(&stack, 0, sizeof stack);
  stack.ss_sp = base + shiba_overflow_page;
  stack.ss_size = len;
  if (sigaltstack(&stack, NULL) != 0) {
    munmap(base, total);
    return;
  }
  shiba_altstack = base;
  shiba_altstack_len = total;
}

/// From `main`: the handler for SIGSEGV and SIGBUS where they are still the
/// default (a sanitizer's stays), then the main thread's guard and stack.
void shiba_rt_overflow_main(void) {
  long page = sysconf(_SC_PAGESIZE);
  if (page > 0) {
    shiba_overflow_page = (size_t)page;
  }
  int signals[2] = {SIGSEGV, SIGBUS};
  for (int i = 0; i < 2; i++) {
    struct sigaction action;
    // Only the handler: macOS keeps a caught signal's `SA_SIGINFO` across exec.
    if (sigaction(signals[i], NULL, &action) != 0 ||
        action.sa_handler != SIG_DFL) {
      continue;
    }
    memset(&action, 0, sizeof action);
    action.sa_sigaction = shiba_overflow_handler;
    action.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sigemptyset(&action.sa_mask);
    if (sigaction(signals[i], &action, NULL) == 0) {
      shiba_overflow_on = 1;
    }
  }
  if (shiba_overflow_on) {
    shiba_guard_main = 1;
    shiba_overflow_guard();
    shiba_overflow_altstack();
  }
}

/// A spawned thread starting: its guard and signal stack.
void shiba_rt_overflow_thread_start(void) {
  if (shiba_overflow_on) {
    shiba_overflow_guard();
    shiba_overflow_altstack();
  }
}

/// A spawned thread ending: its signal stack is released.
void shiba_rt_overflow_thread_end(void) {
  shiba_guard_lo = shiba_guard_hi = 0;
  if (shiba_altstack == NULL) {
    return;
  }
  stack_t stack;
  memset(&stack, 0, sizeof stack);
  stack.ss_flags = SS_DISABLE;
  stack.ss_size = shiba_altstack_len;
  sigaltstack(&stack, NULL);
  munmap(shiba_altstack, shiba_altstack_len);
  shiba_altstack = NULL;
  shiba_altstack_len = 0;
}
#elif defined(_WIN32)
// A vectored handler reports `EXCEPTION_STACK_OVERFLOW` and each thread keeps a
// stack guarantee for it to run on; the OS finds the guard range itself, so
// no stack bounds are read here (win/sys.c).
void shiba_rt_overflow_main(void) { shiba_win_overflow_main(); }
void shiba_rt_overflow_thread_start(void) { shiba_win_overflow_thread(); }
void shiba_rt_overflow_thread_end(void) {}
#else
void shiba_rt_overflow_main(void) {}
void shiba_rt_overflow_thread_start(void) {}
void shiba_rt_overflow_thread_end(void) {}
#endif
/* ---- end ---- */
