// Processes on Win32 (docs/windows.md): `shiba_rt_spawn`, `shiba_rt_wait`
// and `shiba_rt_kill` for rt.c, as Rust's `std::process` does them on Windows.
//
// - The child gets `CreateProcessW` with an explicit inherited-handle list
//   (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`): only its three standard handles,
//   never a descriptor another thread is handing a different child.
// - The command line is quoted exactly as Rust's `make_command_line` quotes it,
//   and the program is found the way Rust's `resolve_exe` finds it.
// - A pid is the Windows process id. The process handle stays in a table until
//   `shiba_rt_wait` reaps it, so a finished child keeps its exit code (Unix's
//   zombie) and its id cannot be reused under the parent.
// - A process group is a Job Object: a new group's job is created for its
//   leader, and every process the leader starts joins it, as on Unix. Killing a
//   group terminates the job; a group with no live process is gone (ESRCH).
// - Windows has no signals to send: any signal but 0 terminates the process
//   with exit code 1 (`TerminateProcess`, as Rust's `Child::kill`).

#define _CRT_DECLARE_NONSTDC_NAMES 0
#define _CRT_SECURE_NO_WARNINGS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <io.h>

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

#include "shiba_win.h"
#include "pty_internal.h"

// ---- the child and group tables ------------------------------------------------

typedef struct {
  int pid;
  HANDLE process;
} child_entry;

typedef struct {
  int pgid;
  HANDLE job;
} group_entry;

static SRWLOCK table_lock = SRWLOCK_INIT;
static child_entry *children;
static size_t child_count;
static size_t child_cap;
static group_entry *groups;
static size_t group_count;
static size_t group_cap;

// Grow `*items` (of `size`-byte entries) to hold one more: 0, or -ENOMEM.
static int reserve(void **items, size_t *cap, size_t count, size_t size) {
  if (count < *cap) {
    return 0;
  }
  size_t bigger = *cap == 0 ? 16 : *cap * 2;
  void *grown = realloc(*items, bigger * size);
  if (grown == NULL) {
    return -ENOMEM;
  }
  *items = grown;
  *cap = bigger;
  return 0;
}

// Call with `table_lock` held.
static child_entry *find_child(int pid) {
  for (size_t i = 0; i < child_count; i++) {
    if (children[i].pid == pid) {
      return &children[i];
    }
  }
  return NULL;
}

// Call with `table_lock` held.
static group_entry *find_group(int pgid) {
  for (size_t i = 0; i < group_count; i++) {
    if (groups[i].pgid == pgid) {
      return &groups[i];
    }
  }
  return NULL;
}

// Close and forget the group's job. Call with `table_lock` held exclusively.
static void drop_group(group_entry *group) {
  CloseHandle(group->job);
  *group = groups[--group_count];
}

// The number of processes still running in `job`.
static DWORD job_active(HANDLE job) {
  JOBOBJECT_BASIC_ACCOUNTING_INFORMATION info;
  if (!QueryInformationJobObject(job, JobObjectBasicAccountingInformation, &info, sizeof info,
                                 NULL)) {
    return 0;
  }
  return info.ActiveProcesses;
}

// A second handle to `process` the caller owns, so a wait on it cannot race
// a reaper closing the table's copy. NULL with `*code` set on failure.
static HANDLE copy_handle(HANDLE process, int *code) {
  HANDLE copy = NULL;
  if (!DuplicateHandle(GetCurrentProcess(), process, GetCurrentProcess(), &copy, 0, FALSE,
                       DUPLICATE_SAME_ACCESS)) {
    *code = -shiba_win_errno(GetLastError());
    return NULL;
  }
  return copy;
}

// ---- the command line ------------------------------------------------------------

typedef struct {
  char *data;
  size_t len;
  size_t cap;
} text_buf;

static int put(text_buf *buf, char c) {
  if (buf->len + 1 >= buf->cap) {
    size_t bigger = buf->cap == 0 ? 256 : buf->cap * 2;
    char *grown = realloc(buf->data, bigger);
    if (grown == NULL) {
      return -ENOMEM;
    }
    buf->data = grown;
    buf->cap = bigger;
  }
  buf->data[buf->len++] = c;
  buf->data[buf->len] = 0;
  return 0;
}

static int put_repeat(text_buf *buf, char c, size_t times) {
  for (size_t i = 0; i < times; i++) {
    if (put(buf, c) != 0) {
      return -ENOMEM;
    }
  }
  return 0;
}

// One argument, as Rust's `append_arg`: quoted when empty, when it holds a
// space or a tab, or when `force`; a `"` is escaped with a backslash, and the
// backslashes before it (and before a closing quote) are doubled.
static int put_arg(text_buf *buf, const char *arg, int force) {
  int quote = force || arg[0] == 0 || strpbrk(arg, " \t") != NULL;
  if (quote && put(buf, '"') != 0) {
    return -ENOMEM;
  }
  size_t backslashes = 0;
  for (const char *at = arg; *at != 0; at++) {
    if (*at == '\\') {
      backslashes++;
    } else {
      if (*at == '"' && put_repeat(buf, '\\', backslashes + 1) != 0) {
        return -ENOMEM;
      }
      backslashes = 0;
    }
    if (put(buf, *at) != 0) {
      return -ENOMEM;
    }
  }
  if (quote && (put_repeat(buf, '\\', backslashes) != 0 || put(buf, '"') != 0)) {
    return -ENOMEM;
  }
  return 0;
}

// ---- the environment block ---------------------------------------------------------

// The length of the name part of `entry` (UTF-16). A leading `=` belongs to
// the name, as in the CRT's `=C:=C:\dir` entries.
static size_t wide_name_len(const wchar_t *entry) {
  const wchar_t *equals = wcschr(entry + (entry[0] == L'=' ? 1 : 0), L'=');
  return equals == NULL ? wcslen(entry) : (size_t)(equals - entry);
}

// Whether two names are the same variable: Windows ignores case.
static int same_name(const wchar_t *a, size_t a_len, const wchar_t *b, size_t b_len) {
  return a_len == b_len &&
         CompareStringOrdinal(a, (int)a_len, b, (int)b_len, TRUE) == CSTR_EQUAL;
}

typedef struct {
  wchar_t *data;
  size_t len;
  size_t cap;
} wide_buf;

static int put_wide(wide_buf *buf, const wchar_t *text, size_t len) {
  if (buf->len + len + 2 > buf->cap) {
    size_t bigger = buf->cap == 0 ? 4096 : buf->cap;
    while (buf->len + len + 2 > bigger) {
      bigger *= 2;
    }
    wchar_t *grown = realloc(buf->data, bigger * sizeof(wchar_t));
    if (grown == NULL) {
      return -ENOMEM;
    }
    buf->data = grown;
    buf->cap = bigger;
  }
  memcpy(buf->data + buf->len, text, len * sizeof(wchar_t));
  buf->len += len;
  return 0;
}

// The child's environment block (for CREATE_UNICODE_ENVIRONMENT), or NULL in
// `*block` to inherit the parent's unchanged. `overrides` are the `env`
// entries as UTF-16: `NAME=VALUE` sets, a bare `NAME` removes. 0, or -errno.
static int build_env(wchar_t **overrides, size_t envc, int clear, wchar_t **block) {
  *block = NULL;
  if (envc == 0 && !clear) {
    return 0;
  }
  wide_buf buf = {NULL, 0, 0};
  int code = 0;
  if (!clear) {
    wchar_t *parent = GetEnvironmentStringsW();
    if (parent == NULL) {
      return -ENOMEM;
    }
    for (const wchar_t *at = parent; code == 0 && *at != 0; at += wcslen(at) + 1) {
      size_t name = wide_name_len(at);
      int replaced = 0;
      for (size_t i = 0; i < envc && !replaced; i++) {
        replaced = same_name(at, name, overrides[i], wide_name_len(overrides[i]));
      }
      if (!replaced) {
        code = put_wide(&buf, at, wcslen(at) + 1);
      }
    }
    FreeEnvironmentStringsW(parent);
  }
  for (size_t i = 0; code == 0 && i < envc; i++) {
    if (overrides[i][0] != 0 && wcschr(overrides[i] + 1, L'=') != NULL) {
      code = put_wide(&buf, overrides[i], wcslen(overrides[i]) + 1);
    }
  }
  if (code == 0) {
    // An empty block is still two NULs; otherwise one ends the last entry.
    code = put_wide(&buf, L"\0", buf.len == 0 ? 2 : 1);
  }
  if (code != 0) {
    free(buf.data);
    return code;
  }
  *block = buf.data;
  return 0;
}

// The value of `PATH` among the overrides, when they set it.
static const wchar_t *override_path(wchar_t **overrides, size_t envc) {
  for (size_t i = envc; i > 0; i--) {
    const wchar_t *entry = overrides[i - 1];
    size_t name = wide_name_len(entry);
    if (same_name(entry, name, L"PATH", 4) && entry[name] == L'=') {
      return entry + name + 1;
    }
  }
  return NULL;
}

// ---- a batch file's command line ---------------------------------------------------

// Append `arg` to a batch file's command line as Rust's `append_bat_arg` does:
// quoted when empty, when it ends in `\`, when it holds an ASCII character
// that is neither a letter, a digit nor one of `#$*+-./:?@\_`, or when it holds
// a control character. Inside the quotes `"` is doubled with the backslashes
// before it doubled, and `%` (and `\r`) become `%%cd:~,` — a zero-length
// substring of `%CD%` — so cmd.exe expands no variable in the argument. 0, or
// -errno.
static int put_bat_arg(wide_buf *buf, const char *arg, int quote) {
  wchar_t *wide = shiba_win_wide(arg);
  if (wide == NULL) {
    return -errno;
  }
  size_t len = wcslen(wide);
  if (len == 0 || wide[len - 1] == L'\\') {
    quote = 1;
  }
  for (size_t i = 0; i < len; i++) {
    wchar_t c = wide[i];
    if (c < 0x80 && !((c >= L'a' && c <= L'z') || (c >= L'A' && c <= L'Z') ||
                      (c >= L'0' && c <= L'9') || wcschr(L"#$*+-./:?@\\_", c) != NULL)) {
      quote = 1;
    } else if (c < 0x20 || (c >= 0x7f && c <= 0x9f)) {
      quote = 1;
    }
  }
  int code = 0;
  if (quote) {
    code = put_wide(buf, L"\"", 1);
  }
  size_t backslashes = 0;
  for (size_t i = 0; code == 0 && i < len; i++) {
    wchar_t c = wide[i];
    if (c == L'\\') {
      backslashes++;
    } else {
      if (c == L'"') {
        for (size_t k = 0; code == 0 && k < backslashes; k++) {
          code = put_wide(buf, L"\\", 1);
        }
        if (code == 0) {
          code = put_wide(buf, L"\"", 1);
        }
      } else if (c == L'%' || c == L'\r') {
        code = put_wide(buf, L"%%cd:~,", 7);
      }
      backslashes = 0;
    }
    if (code == 0) {
      code = put_wide(buf, &c, 1);
    }
  }
  if (quote && code == 0) {
    for (size_t k = 0; k < backslashes && code == 0; k++) {
      code = put_wide(buf, L"\\", 1);
    }
    if (code == 0) {
      code = put_wide(buf, L"\"", 1);
    }
  }
  free(wide);
  return code;
}

// The command line that runs batch file `script` (UTF-16) with `args`, as
// Rust's `make_bat_command_line` builds it: `cmd.exe /e:ON /v:OFF /d /c
// ""script" arg..."`, the extra pair of quotes keeping cmd.exe from reading
// the arguments as its own. A script whose name holds `"` or ends in `\`, and
// an argument holding `\r` or `\n`, are refused by this runtime as Rust refuses
// them (-EINVAL). (A `^` or `%` in the script name runs as rustc runs it.) 0,
// or -errno.
static int put_bat_command_line(wide_buf *buf, const wchar_t *script,
                                const char *const *args, size_t argc) {
  const wchar_t *prefix = L"cmd.exe /e:ON /v:OFF /d /c \"";
  size_t len = wcslen(script);
  for (size_t i = 0; i < len; i++) {
    if (script[i] == L'"') {
      return -EINVAL;
    }
  }
  if (len > 0 && script[len - 1] == L'\\') {
    return -EINVAL;
  }
  int code = put_wide(buf, prefix, wcslen(prefix));
  if (code == 0) {
    code = put_wide(buf, L"\"", 1);
  }
  if (code == 0) {
    code = put_wide(buf, script, len);
  }
  if (code == 0) {
    code = put_wide(buf, L"\"", 1);
  }
  for (size_t i = 0; code == 0 && i < argc; i++) {
    if (strpbrk(args[i], "\r\n") != NULL) {
      return -EINVAL;
    }
    code = put_wide(buf, L" ", 1);
    if (code == 0) {
      code = put_bat_arg(buf, args[i], 0);
    }
  }
  if (code == 0) {
    code = put_wide(buf, L"\"", 1);
  }
  return code;
}

// ---- finding the program ---------------------------------------------------------

static int is_file(const wchar_t *path) {
  DWORD attributes = GetFileAttributesW(path);
  return attributes != INVALID_FILE_ATTRIBUTES && (attributes & FILE_ATTRIBUTE_DIRECTORY) == 0;
}

// `dir` + `\` + `name`, from malloc, or NULL.
static wchar_t *join(const wchar_t *dir, size_t dir_len, const wchar_t *name) {
  size_t name_len = wcslen(name);
  wchar_t *path = malloc((dir_len + name_len + 2) * sizeof(wchar_t));
  if (path == NULL) {
    return NULL;
  }
  memcpy(path, dir, dir_len * sizeof(wchar_t));
  size_t at = dir_len;
  if (at > 0 && path[at - 1] != L'\\' && path[at - 1] != L'/') {
    path[at++] = L'\\';
  }
  memcpy(path + at, name, (name_len + 1) * sizeof(wchar_t));
  return path;
}

// `name` in one of `list`'s `;`-separated directories (quotes stripped), or NULL.
static wchar_t *search_list(const wchar_t *list, const wchar_t *name) {
  while (list != NULL && *list != 0) {
    const wchar_t *end = wcschr(list, L';');
    size_t len = end == NULL ? wcslen(list) : (size_t)(end - list);
    const wchar_t *dir = list;
    if (len >= 2 && dir[0] == L'"' && dir[len - 1] == L'"') {
      dir++;
      len -= 2;
    }
    if (len > 0) {
      wchar_t *path = join(dir, len, name);
      if (path != NULL && is_file(path)) {
        return path;
      }
      free(path);
    }
    list = end == NULL ? NULL : end + 1;
  }
  return NULL;
}

// `name` in the directory a Win32 call fills in (`GetSystemDirectoryW` and
// the like), or NULL.
static wchar_t *search_dir(UINT(WINAPI *fill)(LPWSTR, UINT), const wchar_t *name) {
  wchar_t dir[MAX_PATH + 1];
  UINT len = fill(dir, MAX_PATH + 1);
  if (len == 0 || len > MAX_PATH) {
    return NULL;
  }
  wchar_t *path = join(dir, len, name);
  if (path != NULL && is_file(path)) {
    return path;
  }
  free(path);
  return NULL;
}

// The program to run, as Rust's `resolve_exe`: a path is taken as given (with
// `.exe` added when it has no extension and that file exists); a bare name gets
// `.exe` when it has no extension and is looked for in the child's `PATH` when
// the command sets one, this program's directory, the system directory, the
// Windows directory and then the parent's `PATH`. NULL with `*code` set.
static wchar_t *resolve_program(const wchar_t *program, const wchar_t *child_path, int *code) {
  *code = -ENOMEM;
  const wchar_t *base = program;
  for (const wchar_t *at = program; *at != 0; at++) {
    if (*at == L'\\' || *at == L'/' || (*at == L':' && at == program + 1)) {
      base = at + 1;
    }
  }
  int has_dir = base != program;
  size_t len = wcslen(program);
  wchar_t *with_exe = malloc((len + 5) * sizeof(wchar_t));
  if (with_exe == NULL) {
    return NULL;
  }
  memcpy(with_exe, program, (len + 1) * sizeof(wchar_t));
  if (wcschr(base, L'.') == NULL) {
    wcscat(with_exe, L".exe");
  }
  if (has_dir) {
    if (!is_file(with_exe)) {
      memcpy(with_exe, program, (len + 1) * sizeof(wchar_t));
    }
    *code = 0;
    return with_exe;
  }
  wchar_t *found = search_list(child_path, with_exe);
  if (found == NULL) {
    wchar_t self[MAX_PATH + 1];
    DWORD self_len = GetModuleFileNameW(NULL, self, MAX_PATH + 1);
    if (self_len > 0 && self_len <= MAX_PATH) {
      while (self_len > 0 && self[self_len - 1] != L'\\' && self[self_len - 1] != L'/') {
        self_len--;
      }
      wchar_t *path = join(self, self_len, with_exe);
      if (path != NULL && is_file(path)) {
        found = path;
      } else {
        free(path);
      }
    }
  }
  if (found == NULL) {
    found = search_dir(GetSystemDirectoryW, with_exe);
  }
  if (found == NULL) {
    found = search_dir(GetWindowsDirectoryW, with_exe);
  }
  if (found == NULL) {
    DWORD need = GetEnvironmentVariableW(L"PATH", NULL, 0);
    wchar_t *parent_path = need == 0 ? NULL : malloc(need * sizeof(wchar_t));
    if (parent_path != NULL && GetEnvironmentVariableW(L"PATH", parent_path, need) < need) {
      found = search_list(parent_path, with_exe);
    }
    free(parent_path);
  }
  free(with_exe);
  *code = found == NULL ? -ENOENT : 0;
  return found;
}

// Whether `path` names a batch file, which `CreateProcessW` would hand to
// `cmd.exe` with its own, different quoting rules.
static int is_batch(const wchar_t *path) {
  size_t len = wcslen(path);
  // Windows drops trailing dots and spaces, so `x.bat.` still runs as a batch file.
  while (len > 0 && (path[len - 1] == L'.' || path[len - 1] == L' ')) {
    len--;
  }
  return len >= 4 && (_wcsnicmp(path + len - 4, L".bat", 4) == 0 || _wcsnicmp(path + len - 4, L".cmd", 4) == 0);
}

// ---- standard handles --------------------------------------------------------------

// An inheritable handle for the child's standard stream `which` (STD_*_HANDLE)
// in `mode` (0 inherit, 1 NUL, 2 pipe); for a pipe, `*parent_fd` receives the
// parent's end as a descriptor. NULL with `*code` 0 when there is nothing to
// give (no console). Returns the handle, or NULL with `*code` set.
static HANDLE child_stream(DWORD which, int mode, int *parent_fd, int *code) {
  *code = 0;
  HANDLE self = GetCurrentProcess();
  if (mode == 0) {
    HANDLE own = GetStdHandle(which);
    HANDLE copy = NULL;
    if (own == NULL || own == INVALID_HANDLE_VALUE ||
        !DuplicateHandle(self, own, self, &copy, 0, TRUE, DUPLICATE_SAME_ACCESS)) {
      return NULL;
    }
    return copy;
  }
  SECURITY_ATTRIBUTES inherit = {sizeof inherit, NULL, TRUE};
  if (mode == 1) {
    HANDLE null = CreateFileW(L"NUL", GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
                              &inherit, OPEN_EXISTING, 0, NULL);
    if (null == INVALID_HANDLE_VALUE) {
      *code = -shiba_win_errno(GetLastError());
      return NULL;
    }
    return null;
  }
  HANDLE read_end = NULL;
  HANDLE write_end = NULL;
  SECURITY_ATTRIBUTES private = {sizeof private, NULL, FALSE};
  if (!CreatePipe(&read_end, &write_end, &private, 65536)) {
    *code = -shiba_win_errno(GetLastError());
    return NULL;
  }
  int input = which == STD_INPUT_HANDLE;
  HANDLE child_end = input ? read_end : write_end;
  HANDLE parent_end = input ? write_end : read_end;
  int fd = _open_osfhandle((intptr_t)parent_end, _O_BINARY | _O_NOINHERIT);
  if (fd < 0 || !SetHandleInformation(child_end, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)) {
    *code = fd < 0 ? -EMFILE : -shiba_win_errno(GetLastError());
    if (fd >= 0) {
      _close(fd);
    } else {
      CloseHandle(parent_end);
    }
    CloseHandle(child_end);
    return NULL;
  }
  *parent_fd = fd;
  return child_end;
}

// The program `cmd.exe`, from the system directory, as Rust's `command_prompt`
// finds it. NULL on failure.
static wchar_t *command_prompt(void) {
  wchar_t dir[MAX_PATH + 1];
  UINT len = GetSystemDirectoryW(dir, MAX_PATH + 1);
  if (len == 0 || len > MAX_PATH) {
    return NULL;
  }
  return join(dir, len, L"cmd.exe");
}

// ---- spawn ---------------------------------------------------------------------------

// Everything a child's `CreateProcessW` call needs besides its streams and
// group: the command line, the program, the environment block and the
// directory. Every field is malloc'd and owned by the caller.
typedef struct {
  text_buf line;
  wchar_t *wide_line;
  wchar_t *resolved;
  wchar_t *cwd;
  wchar_t *env_block;
} spawn_inputs;

static void spawn_inputs_free(spawn_inputs *in) {
  free(in->env_block);
  free(in->cwd);
  free(in->resolved);
  free(in->wide_line);
  free(in->line.data);
  memset(in, 0, sizeof *in);
}

// Run the batch file `in->resolved` through `cmd.exe`: `in->resolved` becomes
// the system directory's `cmd.exe`, and `in->wide_line` the batch command line.
// `in->line` keeps the UTF-8 text of that line for nothing (it is freed with
// the rest). 0, or -errno.
static int spawn_batch_inputs(spawn_inputs *in, const char *const *args, size_t argc) {
  wide_buf line = {NULL, 0, 0};
  int code = put_bat_command_line(&line, in->resolved, args, argc);
  if (code == 0 && line.len >= 32767) {
    code = -E2BIG;
  }
  if (code != 0) {
    free(line.data);
    return code;
  }
  code = put_wide(&line, L"\0", 1);
  wchar_t *prompt = code == 0 ? command_prompt() : NULL;
  if (code == 0 && prompt == NULL) {
    code = -ENOENT;
  }
  if (code != 0) {
    free(prompt);
    free(line.data);
    return code;
  }
  free(in->resolved);
  free(in->wide_line);
  in->resolved = prompt;
  in->wide_line = line.data;
  return 0;
}

// Build them from the caller's arguments: 0, or -errno. A batch file is run
// through `cmd.exe`, as Rust's `std::process::Command` runs one: the program
// becomes the system directory's `cmd.exe` and the command line `cmd.exe
// /e:ON /v:OFF /d /c ""<batch>" <args>"` (Rust's `make_bat_command_line`,
// `append_bat_arg` quoting), since `CreateProcessW` would otherwise run the
// batch file with cmd.exe's own, different, quoting.
static int spawn_inputs_prepare(spawn_inputs *in, const char *program,
                                const char *const *args, size_t argc,
                                const char *const *env, size_t envc, int env_clear,
                                const char *cwd) {
  memset(in, 0, sizeof *in);
  if (strchr(program, '"') != NULL) {
    return -EINVAL;
  }
  // The command line: the program as given, always quoted, then the arguments.
  int code = put_arg(&in->line, program, 1);
  for (size_t i = 0; code == 0 && i < argc; i++) {
    code = put(&in->line, ' ');
    if (code == 0) {
      code = put_arg(&in->line, args[i], 0);
    }
  }
  if (code != 0) {
    goto fail;
  }
  in->wide_line = shiba_win_wide(in->line.data);
  wchar_t *wide_program = shiba_win_wide(program);
  if (in->wide_line == NULL || wide_program == NULL) {
    code = -errno;
    free(wide_program);
    goto fail;
  }
  if (wcslen(in->wide_line) >= 32767) {
    code = -E2BIG;
    free(wide_program);
    goto fail;
  }
  if (cwd != NULL) {
    in->cwd = shiba_win_path(cwd);
    if (in->cwd == NULL) {
      code = -errno;
      free(wide_program);
      goto fail;
    }
  }
  wchar_t **overrides = NULL;
  if (envc > 0) {
    overrides = calloc(envc, sizeof(wchar_t *));
    if (overrides == NULL) {
      code = -ENOMEM;
      free(wide_program);
      goto fail;
    }
    for (size_t i = 0; i < envc; i++) {
      overrides[i] = shiba_win_wide(env[i]);
      if (overrides[i] == NULL) {
        code = -errno;
        break;
      }
    }
  }
  if (code == 0) {
    code = build_env(overrides, envc, env_clear, &in->env_block);
  }
  if (code == 0) {
    in->resolved = resolve_program(wide_program, override_path(overrides, envc), &code);
  }
  if (code == 0 && is_batch(in->resolved)) {
    code = spawn_batch_inputs(in, args, argc);
  }
  if (overrides != NULL) {
    for (size_t i = 0; i < envc; i++) {
      free(overrides[i]);
    }
    free(overrides);
  }
  free(wide_program);
  if (code != 0) {
    goto fail;
  }
  return 0;
fail:
  spawn_inputs_free(in);
  return code;
}

// Put the child `info` into its job (when there is one), let it run, and
// register it in the child and group tables (`new_job`: the job is a new
// group's, so it becomes the group entry). The table owns the process handle
// on success; on failure the process is terminated and closed. 0, or -errno.
static int adopt_child(PROCESS_INFORMATION *info, HANDLE *job, int new_job) {
  if (*job != NULL) {
    if (!AssignProcessToJobObject(*job, info->hProcess)) {
      int code = -shiba_win_errno(GetLastError());
      TerminateProcess(info->hProcess, 1);
      WaitForSingleObject(info->hProcess, INFINITE);
      CloseHandle(info->hProcess);
      CloseHandle(info->hThread);
      info->hProcess = NULL;
      info->hThread = NULL;
      return code;
    }
    ResumeThread(info->hThread);
  }
  CloseHandle(info->hThread);
  info->hThread = NULL;
  AcquireSRWLockExclusive(&table_lock);
  int code = reserve((void **)&children, &child_cap, child_count, sizeof *children);
  if (code == 0 && new_job) {
    code = reserve((void **)&groups, &group_cap, group_count, sizeof *groups);
  }
  if (code == 0) {
    children[child_count++] = (child_entry){(int)info->dwProcessId, info->hProcess};
    if (new_job) {
      groups[group_count++] = (group_entry){(int)info->dwProcessId, *job};
      *job = NULL;
    }
  }
  ReleaseSRWLockExclusive(&table_lock);
  if (code != 0) {
    TerminateProcess(info->hProcess, 1);
    CloseHandle(info->hProcess);
    info->hProcess = NULL;
  } else {
    info->hProcess = NULL; // the table's now
  }
  return code;
}

int shiba_win_spawn(const char *program, const char *const *args, size_t argc,
                    const char *const *env, size_t envc, int env_clear, const char *cwd,
                    int in_mode, int out_mode, int err_mode, int process_group, int session,
                    uint32_t creation_flags, int32_t *out) {
  out[1] = -1;
  out[2] = -1;
  out[3] = -1;
  int code = 0;
  spawn_inputs in;
  memset(&in, 0, sizeof in);
  LPPROC_THREAD_ATTRIBUTE_LIST attributes = NULL;
  HANDLE job = NULL;
  int new_job = 0;
  HANDLE streams[3] = {NULL, NULL, NULL};
  int fds[3] = {-1, -1, -1};
  PROCESS_INFORMATION info = {0};

  code = spawn_inputs_prepare(&in, program, args, argc, env, envc, env_clear, cwd);
  if (code != 0) {
    goto done;
  }

  // The group: a new one is a new job for this child; joining one finds its job.
  if (process_group == 0 || session) {
    job = CreateJobObjectW(NULL, NULL);
    if (job == NULL) {
      code = -shiba_win_errno(GetLastError());
      goto done;
    }
    new_job = 1;
  } else if (process_group > 0) {
    AcquireSRWLockShared(&table_lock);
    group_entry *group = find_group(process_group);
    if (group != NULL) {
      job = copy_handle(group->job, &code);
    } else {
      code = -EPERM;
    }
    ReleaseSRWLockShared(&table_lock);
    if (job == NULL) {
      goto done;
    }
  }

  // The standard streams, and the list of the only handles the child inherits.
  streams[0] = child_stream(STD_INPUT_HANDLE, in_mode, &fds[0], &code);
  if (code == 0) {
    streams[1] = child_stream(STD_OUTPUT_HANDLE, out_mode, &fds[1], &code);
  }
  if (code == 0 && err_mode != 3) {
    streams[2] = child_stream(STD_ERROR_HANDLE, err_mode, &fds[2], &code);
  }
  if (code != 0) {
    goto done;
  }
  HANDLE child_err = err_mode == 3 ? streams[1] : streams[2];
  HANDLE inherited[3];
  DWORD inherited_count = 0;
  for (int i = 0; i < 3; i++) {
    if (streams[i] != NULL) {
      inherited[inherited_count++] = streams[i];
    }
  }
  STARTUPINFOEXW startup;
  memset(&startup, 0, sizeof startup);
  startup.StartupInfo.cb = sizeof startup;
  startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
  startup.StartupInfo.hStdInput = streams[0];
  startup.StartupInfo.hStdOutput = streams[1];
  startup.StartupInfo.hStdError = child_err;
  // The caller's extra flags (CREATE_NO_WINDOW, ...) join ours; they never replace them.
  DWORD flags = CREATE_UNICODE_ENVIRONMENT | (DWORD)creation_flags;
  if (inherited_count > 0) {
    SIZE_T size = 0;
    InitializeProcThreadAttributeList(NULL, 1, 0, &size);
    attributes = malloc(size);
    if (attributes == NULL) {
      code = -ENOMEM;
      goto done;
    }
    if (!InitializeProcThreadAttributeList(attributes, 1, 0, &size)) {
      free(attributes);
      attributes = NULL;
      code = -shiba_win_errno(GetLastError());
      goto done;
    }
    if (!UpdateProcThreadAttribute(attributes, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, inherited,
                                   inherited_count * sizeof(HANDLE), NULL, NULL)) {
      code = -shiba_win_errno(GetLastError());
      goto done;
    }
    startup.lpAttributeList = attributes;
    flags |= EXTENDED_STARTUPINFO_PRESENT;
  }
  if (job != NULL) {
    // Suspended until it is in the job, so nothing it starts escapes the group.
    flags |= CREATE_SUSPENDED;
  }
  if (new_job) {
    // As a new Unix process group: the console's Ctrl-C is not the child's.
    flags |= CREATE_NEW_PROCESS_GROUP;
  }
  if (!CreateProcessW(in.resolved, in.wide_line, NULL, NULL, inherited_count > 0, flags,
                      in.env_block, in.cwd, &startup.StartupInfo, &info)) {
    code = -shiba_win_errno(GetLastError());
    goto done;
  }
  code = adopt_child(&info, &job, new_job);
  if (code != 0) {
    goto done;
  }
  out[0] = (int32_t)info.dwProcessId;
  out[1] = fds[0];
  out[2] = fds[1];
  out[3] = fds[2];
  fds[0] = fds[1] = fds[2] = -1;

done:
  for (int i = 0; i < 3; i++) {
    if (streams[i] != NULL) {
      CloseHandle(streams[i]);
    }
    if (fds[i] >= 0) {
      _close(fds[i]);
    }
  }
  if (attributes != NULL) {
    DeleteProcThreadAttributeList(attributes);
    free(attributes);
  }
  if (job != NULL) {
    CloseHandle(job);
  }
  spawn_inputs_free(&in);
  return code;
}

// ---- pseudo-terminals (ConPTY) ---------------------------------------------------------

// `shiba_rt_spawn_pty`'s Windows body. The child's standard streams are a
// pseudo console of `rows` by `cols` (win/pty.c holds the record a master
// descriptor stands for); its group is a new job, as `shiba_win_spawn` makes
// one for a new process group. `out[0]` is the pid, `out[1]` the master
// descriptor: the read end of the console's output pipe. 0, or -errno.
int shiba_win_spawn_pty(const char *program, const char *const *args, size_t argc,
                        const char *const *env, size_t envc, int env_clear, const char *cwd,
                        int rows, int cols, int32_t *out) {
  out[0] = -1;
  out[1] = -1;
  if (rows <= 0 || rows > 32767 || cols <= 0 || cols > 32767) {
    return -EINVAL;
  }
  shiba_create_pseudo_console create_console = NULL;
  shiba_resize_pseudo_console resize_console = NULL;
  shiba_close_pseudo_console close_console = NULL;
  int code = shiba_win_pty_api(&create_console, &resize_console, &close_console);
  if (code != 0) {
    return code;
  }
  (void)resize_console;
  spawn_inputs in;
  memset(&in, 0, sizeof in);
  HANDLE in_read = NULL;
  HANDLE in_write = NULL;
  HANDLE out_read = NULL;
  HANDLE out_write = NULL;
  shiba_hpcon console = NULL;
  LPPROC_THREAD_ATTRIBUTE_LIST attributes = NULL;
  PROCESS_INFORMATION info = {0};
  HANDLE waiter_process = NULL;
  HANDLE job = NULL;
  int master = -1;

  code = spawn_inputs_prepare(&in, program, args, argc, env, envc, env_clear, cwd);
  if (code != 0) {
    goto done;
  }
  // The console's pipes: the child reads `in_read` and writes `out_write`, and
  // the parent keeps the other two ends. ConPTY makes its own inheritable
  // copies, so neither end needs to be inheritable here.
  if (!CreatePipe(&in_read, &in_write, NULL, 0)) {
    code = -shiba_win_errno(GetLastError());
    goto done;
  }
  if (!CreatePipe(&out_read, &out_write, NULL, 0)) {
    code = -shiba_win_errno(GetLastError());
    goto done;
  }
  COORD size = {(SHORT)cols, (SHORT)rows};
  // Flags 0: no PSEUDOCONSOLE_INHERIT_CURSOR, so ConPTY asks no terminal for
  // its cursor position (`ESC[6n`).
  if (FAILED(create_console(size, in_read, out_write, 0, &console))) {
    console = NULL;
    code = -shiba_win_errno(GetLastError());
    goto done;
  }
  SIZE_T attr_size = 0;
  InitializeProcThreadAttributeList(NULL, 1, 0, &attr_size);
  attributes = malloc(attr_size);
  if (attributes == NULL) {
    code = -ENOMEM;
    goto done;
  }
  if (!InitializeProcThreadAttributeList(attributes, 1, 0, &attr_size)) {
    code = -shiba_win_errno(GetLastError());
    free(attributes);
    attributes = NULL;
    goto done;
  }
  // The console itself, by value: one attribute and no handle list, since the
  // child inherits nothing.
  if (!UpdateProcThreadAttribute(attributes, 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, console,
                                 sizeof console, NULL, NULL)) {
    code = -shiba_win_errno(GetLastError());
    goto done;
  }
  STARTUPINFOEXW startup;
  memset(&startup, 0, sizeof startup);
  startup.StartupInfo.cb = sizeof startup;
  // Invalid standard handles, as wezterm's portable-pty passes them: when the
  // parent's own are pipes (a redirected host, a test harness) the child would
  // otherwise get those instead of the console.
  startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
  startup.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
  startup.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
  startup.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
  startup.lpAttributeList = attributes;
  // No CREATE_NEW_PROCESS_GROUP: it would disable Ctrl-C in the child and
  // every descendant, so the `\x03` a terminal sends would stop nothing.
  DWORD flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED;
  if (!CreateProcessW(in.resolved, in.wide_line, NULL, NULL, FALSE, flags, in.env_block, in.cwd,
                      &startup.StartupInfo, &info)) {
    code = -shiba_win_errno(GetLastError());
    goto done;
  }
  // The waiter's own handle to the child, so the table's copy can be reaped
  // under it.
  waiter_process = copy_handle(info.hProcess, &code);
  if (waiter_process == NULL) {
    TerminateProcess(info.hProcess, 1);
    goto done;
  }
  job = CreateJobObjectW(NULL, NULL);
  if (job == NULL) {
    code = -shiba_win_errno(GetLastError());
    TerminateProcess(info.hProcess, 1);
    goto done;
  }
  // The parent's ends of the console's pipes (it holds its own copies), and
  // the master descriptor on the read end of the output pipe.
  CloseHandle(in_read);
  in_read = NULL;
  CloseHandle(out_write);
  out_write = NULL;
  master = _open_osfhandle((intptr_t)out_read, _O_BINARY | _O_NOINHERIT);
  if (master < 0) {
    code = -EMFILE;
    TerminateProcess(info.hProcess, 1);
    goto done;
  }
  out_read = NULL; // owned by the descriptor from here on
  code = shiba_win_pty_register(master, in_write, console, waiter_process);
  if (code != 0) {
    TerminateProcess(info.hProcess, 1);
    goto done;
  }
  waiter_process = NULL; // the waiter owns it now
  in_write = NULL;       // the record owns the input pipe and the console
  console = NULL;
  code = adopt_child(&info, &job, 1);
  if (code != 0) {
    goto done;
  }
  out[0] = (int32_t)info.dwProcessId;
  out[1] = master;
  master = -1;

done:
  if (master >= 0) {
    // Forgetting a descriptor that was never registered is a no-op, so this
    // is right whether the table knows it yet or not.
    shiba_win_pty_forget(master);
    _close(master);
  }
  if (info.hProcess != NULL) {
    CloseHandle(info.hProcess);
  }
  if (info.hThread != NULL) {
    CloseHandle(info.hThread);
  }
  if (waiter_process != NULL) {
    CloseHandle(waiter_process);
  }
  if (job != NULL) {
    CloseHandle(job);
  }
  if (attributes != NULL) {
    DeleteProcThreadAttributeList(attributes);
    free(attributes);
  }
  if (console != NULL) {
    close_console(console);
  }
  if (in_write != NULL) {
    CloseHandle(in_write);
  }
  if (in_read != NULL) {
    CloseHandle(in_read);
  }
  if (out_read != NULL) {
    CloseHandle(out_read);
  }
  if (out_write != NULL) {
    CloseHandle(out_write);
  }
  spawn_inputs_free(&in);
  return code;
}

// ---- wait and kill -------------------------------------------------------------------

// Another handle of a child that nobody has waited for yet, which the caller
// closes; NULL if there is none.
void *shiba_win_child_handle(int pid) {
  int code = 0;
  AcquireSRWLockShared(&table_lock);
  child_entry *child = find_child(pid);
  HANDLE process = child == NULL ? NULL : copy_handle(child->process, &code);
  ReleaseSRWLockShared(&table_lock);
  return process;
}

int shiba_win_wait(int pid, int nohang, int32_t *status) {
  int code = 0;
  HANDLE process = NULL;
  AcquireSRWLockShared(&table_lock);
  child_entry *child = find_child(pid);
  if (child == NULL) {
    code = -ECHILD;
  } else {
    process = copy_handle(child->process, &code);
  }
  ReleaseSRWLockShared(&table_lock);
  if (process == NULL) {
    return code;
  }
  DWORD waited = WaitForSingleObject(process, nohang ? 0 : INFINITE);
  DWORD exit_code = 0;
  if (waited == WAIT_TIMEOUT) {
    CloseHandle(process);
    return 0;
  }
  if (waited != WAIT_OBJECT_0 || !GetExitCodeProcess(process, &exit_code)) {
    code = -shiba_win_errno(GetLastError());
    CloseHandle(process);
    return code;
  }
  CloseHandle(process);
  AcquireSRWLockExclusive(&table_lock);
  child = find_child(pid);
  if (child != NULL) {
    CloseHandle(child->process);
    *child = children[--child_count];
  }
  // A group whose leader is reaped and that has nothing left running is gone.
  group_entry *group = find_group(pid);
  if (group != NULL && job_active(group->job) == 0) {
    drop_group(group);
  }
  ReleaseSRWLockExclusive(&table_lock);
  status[0] = (int32_t)exit_code;
  status[1] = 0;
  status[2] = 0;
  return 1;
}

int shiba_win_kill(int pid, int sig) {
  if (pid == 0) {
    return -EINVAL;
  }
  if (pid < 0) {
    int code = -ESRCH;
    AcquireSRWLockExclusive(&table_lock);
    group_entry *group = find_group(-pid);
    if (group != NULL) {
      if (job_active(group->job) == 0) {
        drop_group(group);
      } else if (sig == 0 || TerminateJobObject(group->job, 1)) {
        code = 0;
      } else {
        code = -shiba_win_errno(GetLastError());
      }
    }
    ReleaseSRWLockExclusive(&table_lock);
    return code;
  }
  int code = 0;
  int own = 0;
  HANDLE process = NULL;
  AcquireSRWLockShared(&table_lock);
  child_entry *child = find_child(pid);
  if (child != NULL) {
    own = 1;
    process = copy_handle(child->process, &code);
  }
  ReleaseSRWLockShared(&table_lock);
  if (own && process == NULL) {
    return code;
  }
  if (!own) {
    process = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
                          FALSE, (DWORD)pid);
    if (process == NULL) {
      DWORD error = GetLastError();
      return error == ERROR_INVALID_PARAMETER ? -ESRCH : -shiba_win_errno(error);
    }
  }
  int running = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
  if (!running && !own) {
    // A finished process that is not ours to reap no longer exists.
    code = -ESRCH;
  } else if (running && sig != 0 && !TerminateProcess(process, 1)) {
    DWORD error = GetLastError();
    // It may have finished between the check and the call.
    if (WaitForSingleObject(process, 0) == WAIT_TIMEOUT) {
      code = -shiba_win_errno(error);
    }
  }
  CloseHandle(process);
  return code;
}
