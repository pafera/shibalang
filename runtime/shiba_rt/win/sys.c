// Process-wide POSIX pieces on Win32 (docs/windows.md): environment,
// random bytes, host and process information, over-aligned memory, stack
// overflow reporting, console control events as `std::signal`, and the
// Unix-only calls (`sigaction`, users, process creation, limits) as stubs that
// fail with ENOSYS. Declarations:
// win/include/unistd.h, stdlib.h, signal.h, pwd.h, grp.h, spawn.h,
// sys/wait.h, sys/random.h, sys/resource.h and shiba_win.h.

#define _CRT_DECLARE_NONSTDC_NAMES 0
#define _CRT_SECURE_NO_WARNINGS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <bcrypt.h>

#include <errno.h>
#include <stdlib.h>
#include <string.h>

#include <grp.h>
#include <pwd.h>
#include <signal.h>
#include <spawn.h>
#include <sys/random.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

#include "shiba_win.h"

// ---- environment ----------------------------------------------------------------

static int valid_name(const char *name) {
  return name != NULL && name[0] != 0 && strchr(name, '=') == NULL;
}

int setenv(const char *name, const char *value, int overwrite) {
  if (!valid_name(name) || value == NULL) {
    errno = EINVAL;
    return -1;
  }
  wchar_t *wname = shiba_win_wide(name);
  wchar_t *wvalue = wname == NULL ? NULL : shiba_win_wide(value);
  if (wname == NULL || wvalue == NULL) {
    free(wname);
    return -1;
  }
  int rc = 0;
  if (!overwrite && GetEnvironmentVariableW(wname, NULL, 0) != 0) {
    // Kept as it is.
  } else if (wvalue[0] != 0) {
    // `_wputenv_s` also keeps the CRT's own copy (`getenv`, `TZ`) in step.
    if (_wputenv_s(wname, wvalue) != 0) {
      errno = EINVAL;
      rc = -1;
    }
  } else {
    // The CRT reads an empty value as "remove"; the system keeps it empty.
    _wputenv_s(wname, L"");
    if (!SetEnvironmentVariableW(wname, L"")) {
      rc = shiba_win_fail();
    }
  }
  free(wname);
  free(wvalue);
  return rc;
}

int unsetenv(const char *name) {
  if (!valid_name(name)) {
    errno = EINVAL;
    return -1;
  }
  wchar_t *wname = shiba_win_wide(name);
  if (wname == NULL) {
    return -1;
  }
  _wputenv_s(wname, L"");
  SetEnvironmentVariableW(wname, NULL);
  free(wname);
  return 0;
}

long long shiba_win_getenv(const char *name, unsigned char *out, size_t cap) {
  wchar_t *wname = shiba_win_wide(name);
  if (wname == NULL) {
    return -1;
  }
  DWORD size = 256;
  wchar_t *value = NULL;
  long long result = -1;
  for (;;) {
    wchar_t *bigger = realloc(value, ((size_t)size + 1) * sizeof(wchar_t));
    if (bigger == NULL) {
      break;
    }
    value = bigger;
    DWORD got = GetEnvironmentVariableW(wname, value, size);
    if (got == 0) {
      // Unset, or set and empty.
      if (GetLastError() == ERROR_ENVVAR_NOT_FOUND) {
        break;
      }
      value[0] = 0;
    } else if (got >= size) {
      size = got + 1;
      continue;
    }
    char *utf8 = shiba_win_utf8(value);
    if (utf8 != NULL) {
      size_t length = strlen(utf8);
      memcpy(out, utf8, length < cap ? length : cap);
      free(utf8);
      result = (long long)length;
    }
    break;
  }
  free(value);
  free(wname);
  return result;
}

char *shiba_win_environ(size_t *total) {
  wchar_t *block = GetEnvironmentStringsW();
  if (block == NULL) {
    errno = ENOMEM;
    return NULL;
  }
  size_t used = 0;
  size_t cap = 4096;
  char *out = malloc(cap);
  for (const wchar_t *at = block; out != NULL && *at != 0; at += wcslen(at) + 1) {
    // `=C:=C:\dir` and the like are the CRT's, not variables.
    if (at[0] == L'=') {
      continue;
    }
    char *entry = shiba_win_utf8(at);
    if (entry == NULL) {
      free(out);
      out = NULL;
      break;
    }
    size_t length = strlen(entry) + 1;
    if (used + length > cap) {
      while (used + length > cap) {
        cap *= 2;
      }
      char *bigger = realloc(out, cap);
      if (bigger == NULL) {
        free(out);
        free(entry);
        out = NULL;
        break;
      }
      out = bigger;
    }
    memcpy(out + used, entry, length);
    used += length;
    free(entry);
  }
  FreeEnvironmentStringsW(block);
  if (out == NULL) {
    errno = ENOMEM;
    return NULL;
  }
  *total = used;
  return out;
}

// ---- random bytes ------------------------------------------------------------------

int getentropy(void *buffer, size_t len) {
  unsigned char *at = buffer;
  while (len > 0) {
    ULONG step = len < (1u << 20) ? (ULONG)len : (1u << 20);
    if (BCryptGenRandom(NULL, at, step, BCRYPT_USE_SYSTEM_PREFERRED_RNG) != 0) {
      errno = EIO;
      return -1;
    }
    at += step;
    len -= step;
  }
  return 0;
}

ssize_t getrandom(void *buffer, size_t len, unsigned int flags) {
  (void)flags;
  if (getentropy(buffer, len) != 0) {
    return -1;
  }
  return (ssize_t)len;
}

// ---- host and process ------------------------------------------------------------

pid_t getpid(void) { return (pid_t)GetCurrentProcessId(); }

pid_t getppid(void) { return 0; }

// There are no Unix users: a fixed unprivileged id.
uid_t getuid(void) { return 1000; }
uid_t geteuid(void) { return 1000; }
gid_t getgid(void) { return 1000; }
gid_t getegid(void) { return 1000; }

int gethostname(char *name, int len) {
  wchar_t wide[1024];
  DWORD size = 1024;
  if (len <= 0) {
    errno = EINVAL;
    return -1;
  }
  if (!GetComputerNameExW(ComputerNameDnsHostname, wide, &size)) {
    return shiba_win_fail();
  }
  char *utf8 = shiba_win_utf8(wide);
  if (utf8 == NULL) {
    return -1;
  }
  size_t length = strlen(utf8) + 1;
  // As POSIX: a long name is cut, not refused.
  memcpy(name, utf8, length < (size_t)len ? length : (size_t)len);
  free(utf8);
  return 0;
}

long sysconf(int name) {
  SYSTEM_INFO info;
  switch (name) {
  case _SC_PAGESIZE:
    GetSystemInfo(&info);
    return (long)info.dwPageSize;
  case _SC_NPROCESSORS_CONF:
  case _SC_NPROCESSORS_ONLN:
    return (long)GetActiveProcessorCount(ALL_PROCESSOR_GROUPS);
  case _SC_OPEN_MAX:
    return 8192;
  case _SC_CLK_TCK:
    return 100;
  default:
    errno = EINVAL;
    return -1;
  }
}

int getpagesize(void) { return (int)sysconf(_SC_PAGESIZE); }

unsigned int sleep(unsigned int seconds) {
  Sleep(seconds * 1000u);
  return 0;
}

int usleep(useconds_t micros) {
  Sleep((micros + 999) / 1000);
  return 0;
}

int shiba_win_current_exe(char *out, size_t cap) {
  DWORD size = 512;
  wchar_t *path = NULL;
  for (;;) {
    wchar_t *bigger = realloc(path, (size_t)size * sizeof(wchar_t));
    if (bigger == NULL) {
      free(path);
      errno = ENOMEM;
      return -1;
    }
    path = bigger;
    DWORD got = GetModuleFileNameW(NULL, path, size);
    if (got == 0) {
      free(path);
      return shiba_win_fail();
    }
    if (got < size) {
      break;
    }
    size *= 2;
  }
  char *utf8 = shiba_win_utf8(path);
  free(path);
  if (utf8 == NULL) {
    return -1;
  }
  size_t length = strlen(utf8);
  if (length + 1 > cap) {
    free(utf8);
    errno = ENAMETOOLONG;
    return -1;
  }
  memcpy(out, utf8, length + 1);
  free(utf8);
  return (int)length;
}

// ---- over-aligned memory ---------------------------------------------------------

// `_aligned_malloc` blocks need `_aligned_free`, which `shiba_rt_free` cannot
// tell from `free`: the live ones are listed here, and `shiba_rt_free` asks
// only while the list is not empty.
volatile long shiba_win_aligned_live = 0;
static SRWLOCK aligned_lock = SRWLOCK_INIT;
static void **aligned_list = NULL;
static size_t aligned_len = 0;
static size_t aligned_cap = 0;

int posix_memalign(void **out, size_t align, size_t size) {
  if (align < sizeof(void *) || (align & (align - 1)) != 0) {
    return EINVAL;
  }
  void *block = _aligned_malloc(size == 0 ? 1 : size, align);
  if (block == NULL) {
    return ENOMEM;
  }
  AcquireSRWLockExclusive(&aligned_lock);
  if (aligned_len == aligned_cap) {
    size_t cap = aligned_cap == 0 ? 16 : aligned_cap * 2;
    void **bigger = realloc(aligned_list, cap * sizeof(void *));
    if (bigger == NULL) {
      ReleaseSRWLockExclusive(&aligned_lock);
      _aligned_free(block);
      return ENOMEM;
    }
    aligned_list = bigger;
    aligned_cap = cap;
  }
  aligned_list[aligned_len++] = block;
  InterlockedIncrement(&shiba_win_aligned_live);
  ReleaseSRWLockExclusive(&aligned_lock);
  *out = block;
  return 0;
}

int shiba_win_aligned_free(void *ptr) {
  int found = 0;
  AcquireSRWLockExclusive(&aligned_lock);
  for (size_t i = 0; i < aligned_len; i++) {
    if (aligned_list[i] == ptr) {
      aligned_list[i] = aligned_list[--aligned_len];
      InterlockedDecrement(&shiba_win_aligned_live);
      found = 1;
      break;
    }
  }
  ReleaseSRWLockExclusive(&aligned_lock);
  if (found) {
    _aligned_free(ptr);
  }
  return found;
}

// ---- stack overflow (rt.c, "stack overflow") ------------------------------------

static __declspec(thread) int main_thread = 0;
static volatile LONG overflow_installed = 0;

static void say(const char *text) {
  HANDLE err = GetStdHandle(STD_ERROR_HANDLE);
  DWORD wrote;
  if (err != NULL && err != INVALID_HANDLE_VALUE) {
    WriteFile(err, text, (DWORD)strlen(text), &wrote, NULL);
  }
}

// Rust's report, then an abort as on Unix (exit code 3, which the fixtures and
// `shibac` read as SIGABRT). Rust's own Windows programs end with
// STATUS_STACK_OVERFLOW (0xC00000FD) instead; the abort keeps one outcome on
// every platform. TerminateProcess, not exit: the stack is nearly gone and the
// runtime's state is unknown.
static LONG CALLBACK overflow_handler(PEXCEPTION_POINTERS info) {
  if (info->ExceptionRecord->ExceptionCode == EXCEPTION_STACK_OVERFLOW) {
    say(main_thread ? "\nthread 'main' has overflowed its stack\n"
                    : "\nthread '<unnamed>' has overflowed its stack\n");
    say("fatal runtime error: stack overflow\n");
    TerminateProcess(GetCurrentProcess(), 3);
  }
  return EXCEPTION_CONTINUE_SEARCH;
}

// The handler itself needs stack: leave 64 KiB beyond the guard page.
void shiba_win_overflow_thread(void) {
  if (overflow_installed) {
    ULONG guarantee = 65536;
    SetThreadStackGuarantee(&guarantee);
  }
}

void shiba_win_overflow_main(void) {
  if (AddVectoredExceptionHandler(0, overflow_handler) != NULL) {
    overflow_installed = 1;
    main_thread = 1;
    shiba_win_overflow_thread();
  }
}

// ---- console control events as signals (rt.c, "signals") ---------------------------
//
// Windows has no SIGINT/SIGTERM delivery: a console process gets control
// events on a thread the system starts. Ctrl-C is `std::signal::Signal`'s
// Interrupt (index 0); Ctrl-Break, closing the console window, log-off and
// shutdown are Terminate (index 1). The handler queues the index, as the Unix
// handler writes it to the self-pipe, and `shiba_win_signal_next` takes it.

#define SIGNAL_QUEUE 64

static SRWLOCK signal_lock = SRWLOCK_INIT;
static CONDITION_VARIABLE signal_ready = CONDITION_VARIABLE_INIT;
/// One bit per caught index; an event whose bit is clear gets the default.
static volatile LONG signal_caught;
static int signal_installed;
static unsigned char signal_queue[SIGNAL_QUEUE];
static size_t signal_head;
static size_t signal_count;

// The `std::signal::Signal` indices Windows can deliver (rt.c's
// `shiba_rt_signal_number`): interrupt, terminate, hangup, window change.
#define SIGNAL_INTERRUPT 0
#define SIGNAL_TERMINATE 1
#define SIGNAL_HANGUP 2
#define SIGNAL_WINDOW_CHANGE 6

static int signal_is_caught(int index) {
  return (InterlockedOr(&signal_caught, 0) & (1L << index)) != 0;
}

static void signal_push(int index) {
  AcquireSRWLockExclusive(&signal_lock);
  // A full queue drops the event, as a full Unix self-pipe does.
  if (signal_count < SIGNAL_QUEUE) {
    signal_queue[(signal_head + signal_count) % SIGNAL_QUEUE] = (unsigned char)index;
    signal_count++;
  }
  ReleaseSRWLockExclusive(&signal_lock);
  WakeAllConditionVariable(&signal_ready);
}

static BOOL WINAPI signal_console(DWORD event) {
  int index;
  switch (event) {
  case CTRL_C_EVENT:
    index = SIGNAL_INTERRUPT;
    break;
  case CTRL_BREAK_EVENT:
    index = SIGNAL_TERMINATE;
    break;
  case CTRL_CLOSE_EVENT:
    // The console window closed: a hangup to a program that asked for one, as
    // closing a terminal is on Unix; otherwise the shutdown request.
    index = signal_is_caught(SIGNAL_HANGUP) ? SIGNAL_HANGUP : SIGNAL_TERMINATE;
    break;
  case CTRL_LOGOFF_EVENT:
  case CTRL_SHUTDOWN_EVENT:
    index = SIGNAL_TERMINATE;
    break;
  default:
    return FALSE;
  }
  if (!signal_is_caught(index)) {
    return FALSE;
  }
  signal_push(index);
  if (event == CTRL_CLOSE_EVENT || event == CTRL_LOGOFF_EVENT || event == CTRL_SHUTDOWN_EVENT) {
    // The system ends the process as soon as this returns. Waiting here gives
    // the program the grace the system allows (about 5 s for a closed window)
    // to shut down itself; its exit ends this thread too.
    Sleep(INFINITE);
  }
  return TRUE;
}

// SIGWINCH's stand-in: the console sends no resize event a program can wait on
// beside its input (WINDOW_BUFFER_SIZE_EVENT records are consumed by whoever
// reads input, and Windows Terminal does not send them reliably), so a thread
// polls the window's size and queues the signal when it changes.
static int signal_window_watching;

static DWORD WINAPI signal_window_watch(void *unused) {
  (void)unused;
  int rows = -1, cols = -1;
  int missing = 0;
  for (;;) {
    HANDLE out = CreateFileW(L"CONOUT$", GENERIC_READ | GENERIC_WRITE,
                             FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING, 0, NULL);
    if (out == INVALID_HANDLE_VALUE) {
      // No console (a service, a detached process): nothing will ever resize.
      // A later catch starts a new watcher, in case one is attached by then.
      if (++missing >= 10) {
        AcquireSRWLockExclusive(&signal_lock);
        signal_window_watching = 0;
        ReleaseSRWLockExclusive(&signal_lock);
        return 0;
      }
    } else {
      missing = 0;
      CONSOLE_SCREEN_BUFFER_INFO info;
      if (GetConsoleScreenBufferInfo(out, &info)) {
        int r = info.srWindow.Bottom - info.srWindow.Top + 1;
        int c = info.srWindow.Right - info.srWindow.Left + 1;
        if (rows >= 0 && (r != rows || c != cols) && signal_is_caught(SIGNAL_WINDOW_CHANGE)) {
          signal_push(SIGNAL_WINDOW_CHANGE);
        }
        rows = r;
        cols = c;
      }
      CloseHandle(out);
    }
    Sleep(100);
  }
}

int shiba_win_signal_catch(int index) {
  if (index != SIGNAL_INTERRUPT && index != SIGNAL_TERMINATE && index != SIGNAL_HANGUP &&
      index != SIGNAL_WINDOW_CHANGE) {
    return -EINVAL;
  }
  if (index == SIGNAL_WINDOW_CHANGE) {
    InterlockedOr(&signal_caught, 1L << index);
    AcquireSRWLockExclusive(&signal_lock);
    if (!signal_window_watching) {
      HANDLE thread = CreateThread(NULL, 64 * 1024, signal_window_watch, NULL, 0, NULL);
      if (thread == NULL) {
        int code = shiba_win_errno(GetLastError());
        ReleaseSRWLockExclusive(&signal_lock);
        InterlockedAnd(&signal_caught, ~(1L << index));
        return -code;
      }
      CloseHandle(thread);
      signal_window_watching = 1;
    }
    ReleaseSRWLockExclusive(&signal_lock);
    return 0;
  }
  AcquireSRWLockExclusive(&signal_lock);
  if (!signal_installed) {
    if (!SetConsoleCtrlHandler(signal_console, TRUE)) {
      int code = shiba_win_errno(GetLastError());
      ReleaseSRWLockExclusive(&signal_lock);
      return -code;
    }
    signal_installed = 1;
  }
  ReleaseSRWLockExclusive(&signal_lock);
  if (index == 0) {
    // A process started with CREATE_NEW_PROCESS_GROUP ignores Ctrl-C until
    // this is undone; catching it means wanting it.
    SetConsoleCtrlHandler(NULL, FALSE);
  }
  InterlockedOr(&signal_caught, 1L << index);
  return 0;
}

int shiba_win_signal_reset(int index) {
  if (index != SIGNAL_INTERRUPT && index != SIGNAL_TERMINATE && index != SIGNAL_HANGUP &&
      index != SIGNAL_WINDOW_CHANGE) {
    return -EINVAL;
  }
  InterlockedAnd(&signal_caught, ~(1L << index));
  return 0;
}

int shiba_win_signal_next(int timeout_ms) {
  ULONGLONG deadline = timeout_ms > 0 ? GetTickCount64() + (ULONGLONG)timeout_ms : 0;
  int index = -1;
  AcquireSRWLockExclusive(&signal_lock);
  while (signal_count == 0 && timeout_ms != 0) {
    DWORD wait = INFINITE;
    if (timeout_ms > 0) {
      ULONGLONG now = GetTickCount64();
      if (now >= deadline) {
        break;
      }
      wait = (DWORD)(deadline - now);
    }
    SleepConditionVariableSRW(&signal_ready, &signal_lock, wait, 0);
  }
  if (signal_count > 0) {
    index = signal_queue[signal_head];
    signal_head = (signal_head + 1) % SIGNAL_QUEUE;
    signal_count--;
  }
  ReleaseSRWLockExclusive(&signal_lock);
  return index;
}

// ---- stubs: Unix-only calls ---------------------------------------------------------

#define NOT_HERE(rc)                                                                               \
  do {                                                                                             \
    errno = ENOSYS;                                                                                \
    return (rc);                                                                                   \
  } while (0)

int sigemptyset(sigset_t *set) {
  *set = 0;
  return 0;
}
int sigfillset(sigset_t *set) {
  *set = ~0ull;
  return 0;
}
int sigaddset(sigset_t *set, int sig) {
  if (sig < 1 || sig > 63) {
    errno = EINVAL;
    return -1;
  }
  *set |= 1ull << sig;
  return 0;
}
int sigdelset(sigset_t *set, int sig) {
  if (sig < 1 || sig > 63) {
    errno = EINVAL;
    return -1;
  }
  *set &= ~(1ull << sig);
  return 0;
}
int sigismember(const sigset_t *set, int sig) {
  if (sig < 1 || sig > 63) {
    errno = EINVAL;
    return -1;
  }
  return (*set >> sig) & 1;
}
int sigaction(int sig, const struct sigaction *action, struct sigaction *old) {
  (void)sig;
  (void)action;
  (void)old;
  NOT_HERE(-1);
}
int pthread_sigmask(int how, const sigset_t *set, sigset_t *old) {
  (void)how;
  (void)set;
  if (old != NULL) {
    *old = 0;
  }
  return 0;
}
int kill(pid_t pid, int sig) {
  (void)pid;
  (void)sig;
  NOT_HERE(-1);
}

int getpwnam_r(const char *name, struct passwd *pwd, char *buffer, size_t len,
               struct passwd **result) {
  (void)name;
  (void)pwd;
  (void)buffer;
  (void)len;
  *result = NULL;
  return ENOSYS;
}
int getpwuid_r(uid_t uid, struct passwd *pwd, char *buffer, size_t len, struct passwd **result) {
  (void)uid;
  (void)pwd;
  (void)buffer;
  (void)len;
  *result = NULL;
  return ENOSYS;
}
int getgrnam_r(const char *name, struct group *grp, char *buffer, size_t len,
               struct group **result) {
  (void)name;
  (void)grp;
  (void)buffer;
  (void)len;
  *result = NULL;
  return ENOSYS;
}
int getgrgid_r(gid_t gid, struct group *grp, char *buffer, size_t len, struct group **result) {
  (void)gid;
  (void)grp;
  (void)buffer;
  (void)len;
  *result = NULL;
  return ENOSYS;
}

int posix_spawn(pid_t *pid, const char *path, const void *actions, const void *attr,
                char *const argv[], char *const envp[]) {
  (void)pid;
  (void)path;
  (void)actions;
  (void)attr;
  (void)argv;
  (void)envp;
  return ENOSYS;
}
int posix_spawnp(pid_t *pid, const char *file, const void *actions, const void *attr,
                 char *const argv[], char *const envp[]) {
  return posix_spawn(pid, file, actions, attr, argv, envp);
}
pid_t waitpid(pid_t pid, int *status, int options) {
  (void)pid;
  (void)status;
  (void)options;
  NOT_HERE(-1);
}
pid_t fork(void) { NOT_HERE(-1); }
pid_t setsid(void) { NOT_HERE(-1); }
int setpgid(pid_t pid, pid_t group) {
  (void)pid;
  (void)group;
  NOT_HERE(-1);
}
pid_t getpgid(pid_t pid) {
  (void)pid;
  NOT_HERE(-1);
}
int execve(const char *path, char *const argv[], char *const envp[]) {
  (void)path;
  (void)argv;
  (void)envp;
  NOT_HERE(-1);
}
int execv(const char *path, char *const argv[]) {
  (void)path;
  (void)argv;
  NOT_HERE(-1);
}
int execvp(const char *file, char *const argv[]) {
  (void)file;
  (void)argv;
  NOT_HERE(-1);
}

int getrlimit(int resource, struct rlimit *limit) {
  (void)resource;
  (void)limit;
  NOT_HERE(-1);
}
int setrlimit(int resource, const struct rlimit *limit) {
  (void)resource;
  (void)limit;
  NOT_HERE(-1);
}
