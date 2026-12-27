// File descriptors on Win32 (docs/windows.md): POSIX open/read/write/
// close over UCRT descriptors, always binary, never inherited. Paths are
// UTF-8. A console on fd 0/1/2 is read and written as UTF-16 so UTF-8 text
// shows correctly whatever the code page. Declarations: win/include/unistd.h,
// fcntl.h, poll.h, termios.h, sys/ioctl.h.

// UCRT's non-underscore names (`read`, `open`, ...) would clash with ours.
#define _CRT_DECLARE_NONSTDC_NAMES 0
#define _CRT_SECURE_NO_WARNINGS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <io.h>

#include <errno.h>
#include <limits.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>

#include <fcntl.h>
#include <poll.h>
#include <sys/ioctl.h>
#include <termios.h>
#include <unistd.h>

#include "shiba_win.h"

// A bad descriptor must come back as EBADF, not end the process through the
// CRT's invalid-parameter handler.
static void quiet_invalid_parameter(const wchar_t *expression, const wchar_t *function,
                                    const wchar_t *file, unsigned line, uintptr_t reserved) {
  (void)expression;
  (void)function;
  (void)file;
  (void)line;
  (void)reserved;
}

static void install_quiet_handler(void) {
  static volatile LONG done = 0;
  if (!done) {
    _set_invalid_parameter_handler(quiet_invalid_parameter);
    done = 1;
  }
}

void *shiba_win_handle(int fd) {
  install_quiet_handler();
  if (fd < 0) {
    errno = EBADF;
    return NULL;
  }
  intptr_t handle = _get_osfhandle(fd);
  if (handle == -1 || handle == -2 || handle == 0) {
    errno = EBADF;
    return NULL;
  }
  return (void *)handle;
}

// ---- console text -------------------------------------------------------------

static SRWLOCK console_lock = SRWLOCK_INIT;
// Console input has its own lock: a reader waiting in ReadConsoleW must not
// hold up output.
static SRWLOCK input_lock = SRWLOCK_INIT;
// Whether the console is in raw mode (`shiba_win_tty_raw`): Ctrl-Z is then a
// key like any other, not end of input.
static volatile LONG raw_now;
// Bytes of a UTF-8 sequence a write ended in the middle of, per stdout/stderr.
static unsigned char out_pending[3][4];
static size_t out_pending_len[3];
// Console input already converted, not yet handed out.
static unsigned char in_buffer[4096];
static size_t in_len = 0;
static size_t in_pos = 0;

static int is_console(HANDLE handle) {
  DWORD mode;
  return GetConsoleMode(handle, &mode) != 0;
}

// Whether fd (0, 1 or 2) is a console, remembering the answer for the handle.
static int fd_is_console(int fd, HANDLE handle) {
  static HANDLE seen[3];
  static int answer[3];
  if (seen[fd] != handle) {
    answer[fd] = is_console(handle);
    seen[fd] = handle;
  }
  return answer[fd];
}

// How many bytes of `bytes` (len > 0) end a complete UTF-8 sequence: the rest
// (at most 3) is the start of one that has not all arrived.
static size_t complete_prefix(const unsigned char *bytes, size_t len) {
  size_t back = len < 3 ? len : 3;
  for (size_t i = 1; i <= back; i++) {
    unsigned char b = bytes[len - i];
    if ((b & 0xC0) == 0x80) {
      continue;
    }
    size_t need = b >= 0xF0 ? 4 : b >= 0xE0 ? 3 : b >= 0xC0 ? 2 : 1;
    return need > i ? len - i : len;
  }
  return len;
}

static ssize_t console_write(int fd, HANDLE handle, const unsigned char *data, size_t len) {
  AcquireSRWLockExclusive(&console_lock);
  size_t done = 0;
  ssize_t result = (ssize_t)len;
  while (done < len) {
    unsigned char chunk[4096 + 4];
    size_t have = out_pending_len[fd];
    memcpy(chunk, out_pending[fd], have);
    size_t take = len - done < 4096 ? len - done : 4096;
    memcpy(chunk + have, data + done, take);
    have += take;
    size_t whole = complete_prefix(chunk, have);
    out_pending_len[fd] = have - whole;
    memcpy(out_pending[fd], chunk + whole, have - whole);
    done += take;
    if (whole == 0) {
      continue;
    }
    wchar_t wide[4096 + 4];
    int count = MultiByteToWideChar(CP_UTF8, 0, (const char *)chunk, (int)whole, wide, 4100);
    for (int at = 0; at < count;) {
      DWORD wrote = 0;
      DWORD step = (DWORD)(count - at < 8192 ? count - at : 8192);
      if (!WriteConsoleW(handle, wide + at, step, &wrote, NULL) || wrote == 0) {
        errno = shiba_win_errno(GetLastError());
        result = done - take == 0 && at == 0 ? -1 : (ssize_t)(done - take);
        goto out;
      }
      at += (int)wrote;
    }
  }
out:
  ReleaseSRWLockExclusive(&console_lock);
  return result;
}

static ssize_t console_read(HANDLE handle, unsigned char *out, size_t len) {
  AcquireSRWLockExclusive(&input_lock);
  ssize_t result;
  if (in_pos == in_len) {
    wchar_t wide[1025];
    DWORD count = 0;
    if (!ReadConsoleW(handle, wide, 1024, &count, NULL)) {
      errno = shiba_win_errno(GetLastError());
      result = -1;
      goto out;
    }
    if (count > 0 && wide[count - 1] >= 0xD800 && wide[count - 1] < 0xDC00) {
      DWORD more = 0;
      if (ReadConsoleW(handle, wide + count, 1, &more, NULL)) {
        count += more;
      }
    }
    // Ctrl-Z at the start of a line is end of input, as on Rust; in raw mode
    // it is the key's byte, as on a Unix tty without ISIG.
    if (count == 0 || (wide[0] == 0x1A && !InterlockedOr(&raw_now, 0))) {
      result = 0;
      goto out;
    }
    int bytes = WideCharToMultiByte(CP_UTF8, 0, wide, (int)count, (char *)in_buffer,
                                    (int)sizeof in_buffer, NULL, NULL);
    in_len = bytes > 0 ? (size_t)bytes : 0;
    in_pos = 0;
  }
  size_t take = in_len - in_pos < len ? in_len - in_pos : len;
  memcpy(out, in_buffer + in_pos, take);
  in_pos += take;
  result = (ssize_t)take;
out:
  ReleaseSRWLockExclusive(&input_lock);
  return result;
}

// Whether a console input record is one ReadConsoleW turns into text: a key
// press with a character, or the Alt release that carries an Alt+numpad one.
static int record_is_text(const INPUT_RECORD *r) {
  if (r->EventType != KEY_EVENT || r->Event.KeyEvent.uChar.UnicodeChar == 0) {
    return 0;
  }
  return r->Event.KeyEvent.bKeyDown || r->Event.KeyEvent.wVirtualKeyCode == VK_MENU;
}

// Raw mode only: drop the leading records no read returns (focus, mouse, menu,
// buffer size, key releases, bare modifiers). Left at the head of the queue they
// would fill the peek window and hide the keys behind them. Under the input
// lock, re-peeked, so only records seen to be there are read (the read cannot
// block) and nothing a reader wants is taken.
static void drain_skipped_records(HANDLE handle) {
  if (!TryAcquireSRWLockExclusive(&input_lock)) {
    return;
  }
  INPUT_RECORD records[32];
  DWORD count = 0;
  if (PeekConsoleInputW(handle, records, 32, &count)) {
    DWORD skip = 0;
    while (skip < count && !record_is_text(&records[skip])) {
      skip++;
    }
    if (skip > 0) {
      DWORD dropped = 0;
      (void)ReadConsoleInputW(handle, records, skip, &dropped);
    }
  }
  ReleaseSRWLockExclusive(&input_lock);
}

// ---- read / write -------------------------------------------------------------

ssize_t read(int fd, void *buffer, size_t len) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  if (len > (size_t)1 << 30) {
    len = (size_t)1 << 30;
  }
  if (len == 0) {
    return 0;
  }
  if (fd == 0 && fd_is_console(0, handle)) {
    return console_read(handle, buffer, len);
  }
  DWORD got = 0;
  if (!ReadFile(handle, buffer, (DWORD)len, &got, NULL)) {
    DWORD error = GetLastError();
    if (error == ERROR_BROKEN_PIPE || error == ERROR_HANDLE_EOF) {
      return 0;
    }
    // A directory opens for reading (backup semantics) but cannot be read: as
    // on Unix, EISDIR; and a handle opened without read access is EBADF, but
    // for a standard stream, where std takes that for a missing one.
    BY_HANDLE_FILE_INFORMATION info;
    if (GetFileInformationByHandle(handle, &info) &&
        (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) {
      errno = EISDIR;
    } else if (error == ERROR_ACCESS_DENIED && fd > 2) {
      errno = EBADF;
    } else {
      errno = shiba_win_errno(error);
    }
    return -1;
  }
  return (ssize_t)got;
}

ssize_t write(int fd, const void *buffer, size_t len) {
  // A pseudo-terminal master: the bytes go to the console's input pipe,
  // not to the output pipe this descriptor reads.
  ssize_t pty = shiba_win_pty_write(fd, buffer, len);
  if (pty != SHIBA_PTY_NOT_MASTER) {
    return pty;
  }
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  if (len == 0) {
    return 0;
  }
  if (fd >= 1 && fd <= 2 && fd_is_console(fd, handle)) {
    return console_write(fd, handle, buffer, len);
  }
  if (len > (size_t)1 << 30) {
    len = (size_t)1 << 30;
  }
  DWORD put = 0;
  if (!WriteFile(handle, buffer, (DWORD)len, &put, NULL)) {
    DWORD error = GetLastError();
    // A handle opened without write access is EBADF, as on Unix; see `read`.
    errno = error == ERROR_ACCESS_DENIED && fd > 2 ? EBADF : shiba_win_errno(error);
    return -1;
  }
  return (ssize_t)put;
}

// `pread`/`pwrite` leave the position alone; a synchronous handle's
// OVERLAPPED offset moves it, so it is put back (not atomic against another
// thread using the same descriptor's position).
static ssize_t at_offset(int fd, void *buffer, size_t len, off_t offset, int writing) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  if (offset < 0) {
    errno = EINVAL;
    return -1;
  }
  if (GetFileType(handle) != FILE_TYPE_DISK) {
    errno = ESPIPE;
    return -1;
  }
  if (len > (size_t)1 << 30) {
    len = (size_t)1 << 30;
  }
  LARGE_INTEGER zero = {0}, saved;
  if (!SetFilePointerEx(handle, zero, &saved, FILE_CURRENT)) {
    return shiba_win_fail();
  }
  OVERLAPPED where;
  memset(&where, 0, sizeof where);
  where.Offset = (DWORD)((unsigned long long)offset & 0xFFFFFFFFu);
  where.OffsetHigh = (DWORD)((unsigned long long)offset >> 32);
  DWORD count = 0;
  BOOL ok = writing ? WriteFile(handle, buffer, (DWORD)len, &count, &where)
                    : ReadFile(handle, buffer, (DWORD)len, &count, &where);
  DWORD error = ok ? 0 : GetLastError();
  SetFilePointerEx(handle, saved, NULL, FILE_BEGIN);
  if (!ok) {
    if (error == ERROR_HANDLE_EOF) {
      return 0;
    }
    errno = shiba_win_errno(error);
    return -1;
  }
  return (ssize_t)count;
}

ssize_t pread(int fd, void *buffer, size_t len, off_t offset) {
  return at_offset(fd, buffer, len, offset, 0);
}

ssize_t pwrite(int fd, const void *buffer, size_t len, off_t offset) {
  return at_offset(fd, (void *)buffer, len, offset, 1);
}

off_t lseek(int fd, off_t offset, int whence) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  if (GetFileType(handle) != FILE_TYPE_DISK) {
    errno = ESPIPE;
    return -1;
  }
  return _lseeki64(fd, offset, whence);
}

int close(int fd) {
  if (shiba_win_handle(fd) == NULL) {
    return -1;
  }
  // A pseudo-terminal master: the console closes with its last
  // descriptor.
  shiba_win_pty_forget(fd);
  return _close(fd);
}

static HANDLE duplicate(HANDLE handle);

// Another handle of the open file `fd`, which is closed; NULL if it is not
// open. `_close` closes the one it has, and the C library has no call that
// leaves it open.
void *shiba_win_handle_take(int fd) {
  HANDLE handle = shiba_win_handle(fd);
  HANDLE copy = handle == NULL ? NULL : duplicate(handle);
  close(fd);
  return copy;
}

void shiba_win_handle_close(void *handle) {
  if (handle != NULL && handle != INVALID_HANDLE_VALUE) {
    CloseHandle(handle);
  }
}

// A descriptor that owns `handle`, or -1; the handle is closed then.
int shiba_win_handle_fd(void *handle) {
  if (handle == NULL || handle == INVALID_HANDLE_VALUE) {
    errno = EBADF;
    return -1;
  }
  int fd = _open_osfhandle((intptr_t)handle, _O_BINARY | _O_NOINHERIT);
  if (fd < 0) {
    CloseHandle(handle);
    errno = EMFILE;
  }
  return fd;
}

int dup(int fd) {
  if (shiba_win_handle(fd) == NULL) {
    return -1;
  }
  return _dup(fd);
}

int dup2(int from, int to) {
  if (shiba_win_handle(from) == NULL) {
    return -1;
  }
  if (from == to) {
    return to;
  }
  return _dup2(from, to) == 0 ? to : -1;
}

int pipe(int fds[2]) {
  return _pipe(fds, 65536, _O_BINARY | _O_NOINHERIT);
}

int ftruncate(int fd, off_t len) {
  if (shiba_win_handle(fd) == NULL) {
    return -1;
  }
  if (len < 0) {
    errno = EINVAL;
    return -1;
  }
  errno_t error = _chsize_s(fd, len);
  if (error != 0) {
    errno = error;
    return -1;
  }
  return 0;
}

int fsync(int fd) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  if (GetFileType(handle) != FILE_TYPE_DISK) {
    errno = EINVAL;
    return -1;
  }
  if (FlushFileBuffers(handle)) {
    return 0;
  }
  // A directory handle opened for reading cannot be flushed, and Windows has
  // no directory sync to ask for: a rename there is already durable enough,
  // so it counts as synced (`write_atomic` syncs its directory).
  if (GetLastError() == ERROR_ACCESS_DENIED) {
    FILE_ATTRIBUTE_TAG_INFO tag;
    if (GetFileInformationByHandleEx(handle, FileAttributeTagInfo, &tag, sizeof tag) &&
        (tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) {
      return 0;
    }
    SetLastError(ERROR_ACCESS_DENIED);
  }
  return shiba_win_fail();
}

int fdatasync(int fd) { return fsync(fd); }

int isatty(int fd) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return 0;
  }
  if (!is_console(handle)) {
    errno = ENOTTY;
    return 0;
  }
  return 1;
}

// ---- open / fcntl -------------------------------------------------------------

#define SHARE_ANY (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)

/// What `handle`, opened without following, is: 1 a link, -1 another reparse
/// point (a cloud file, say), 0 neither.
static int link_kind(HANDLE handle) {
  if (GetFileType(handle) != FILE_TYPE_DISK) {
    return 0;
  }
  FILE_ATTRIBUTE_TAG_INFO tag;
  if (GetFileInformationByHandleEx(handle, FileAttributeTagInfo, &tag, sizeof tag)) {
    if ((tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) == 0) {
      return 0;
    }
    return IsReparseTagNameSurrogate(tag.ReparseTag) ? 1 : -1;
  }
  // FAT, which has no links, does not answer that.
  BY_HANDLE_FILE_INFORMATION info;
  return !GetFileInformationByHandle(handle, &info) ||
         (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
}

/// Whether the `len` bytes of a file ID all have the value `byte`.
static int id_is(const void *id, size_t len, int byte) {
  const unsigned char *at = id;
  while (len > 0 && at[len - 1] == byte) {
    len--;
  }
  return len == 0;
}

/// Whether two handles are open on the same file: not when the file system
/// gives no file ID, which is all zeros or all ones. So a cloud file there does
/// not open with `nofollow`.
static int same_file(HANDLE a, HANDLE b) {
  FILE_ID_INFO x;
  FILE_ID_INFO y;
  if (GetFileInformationByHandleEx(a, FileIdInfo, &x, sizeof x) &&
      GetFileInformationByHandleEx(b, FileIdInfo, &y, sizeof y)) {
    return x.VolumeSerialNumber == y.VolumeSerialNumber &&
           !id_is(&x.FileId, sizeof x.FileId, 0) && !id_is(&x.FileId, sizeof x.FileId, 0xff) &&
           memcmp(&x.FileId, &y.FileId, sizeof x.FileId) == 0;
  }
  BY_HANDLE_FILE_INFORMATION m;
  BY_HANDLE_FILE_INFORMATION n;
  if (!GetFileInformationByHandle(a, &m) || !GetFileInformationByHandle(b, &n)) {
    return 0;
  }
  DWORD high = m.nFileIndexHigh;
  DWORD low = m.nFileIndexLow;
  return m.dwVolumeSerialNumber == n.dwVolumeSerialNumber && (high | low) != 0 &&
         (high & low) != 0xffffffff && high == n.nFileIndexHigh && low == n.nFileIndexLow;
}

/// `CreateFileW`, but a link as the last part of `wide` is
/// `ERROR_CANT_RESOLVE_FILENAME`. It truncates only after the check.
static HANDLE open_no_link(const wchar_t *wide, DWORD access, DWORD disposition,
                           DWORD attributes) {
  int truncate = disposition == CREATE_ALWAYS || disposition == TRUNCATE_EXISTING;
  if (truncate) {
    disposition = disposition == CREATE_ALWAYS ? OPEN_ALWAYS : OPEN_EXISTING;
  }
  HANDLE handle = CreateFileW(wide, access, SHARE_ANY, NULL, disposition,
                              attributes | FILE_FLAG_OPEN_REPARSE_POINT, NULL);
  DWORD error = GetLastError();
  if (handle == INVALID_HANDLE_VALUE) {
    // A junction does not open for writing: say that it is a link.
    if (error == ERROR_ACCESS_DENIED) {
      HANDLE probe = CreateFileW(wide, FILE_READ_ATTRIBUTES, SHARE_ANY, NULL, OPEN_EXISTING,
                                 FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, NULL);
      if (probe != INVALID_HANDLE_VALUE) {
        if (link_kind(probe) == 1) {
          error = disposition == CREATE_NEW ? ERROR_FILE_EXISTS : ERROR_CANT_RESOLVE_FILENAME;
        }
        CloseHandle(probe);
      }
    }
    SetLastError(error);
    return handle;
  }
  int created = disposition == OPEN_ALWAYS && error != ERROR_ALREADY_EXISTS;
  int kind = link_kind(handle);
  error = ERROR_SUCCESS;
  if (kind > 0) {
    error = ERROR_CANT_RESOLVE_FILENAME;
  } else if (kind < 0) {
    // Its data comes through the usual open, which would follow a link put
    // there since.
    HANDLE first = handle;
    handle = CreateFileW(wide, access, SHARE_ANY, NULL, OPEN_EXISTING, attributes, NULL);
    error = handle == INVALID_HANDLE_VALUE ? GetLastError()
            : same_file(first, handle)     ? ERROR_SUCCESS
                                           : ERROR_CANT_RESOLVE_FILENAME;
    CloseHandle(first);
  }
  if (error == ERROR_SUCCESS && truncate && !created && GetFileType(handle) == FILE_TYPE_DISK &&
      !SetEndOfFile(handle)) {
    error = GetLastError();
    // A handle that only reads or appends may not truncate: another one to the
    // same file does.
    if (error == ERROR_ACCESS_DENIED) {
      HANDLE writer = ReOpenFile(handle, GENERIC_WRITE, SHARE_ANY,
                                 kind == 0 ? FILE_FLAG_OPEN_REPARSE_POINT : 0);
      // For a plain file it cannot be another: the flag follows no link.
      error = writer == INVALID_HANDLE_VALUE            ? GetLastError()
              : kind != 0 && !same_file(handle, writer) ? ERROR_CANT_RESOLVE_FILENAME
              : SetEndOfFile(writer)                    ? ERROR_SUCCESS
                                                        : GetLastError();
      if (writer != INVALID_HANDLE_VALUE) {
        CloseHandle(writer);
      }
    }
  }
  if (error != ERROR_SUCCESS) {
    if (handle != INVALID_HANDLE_VALUE) {
      CloseHandle(handle);
    }
    SetLastError(error);
    return INVALID_HANDLE_VALUE;
  }
  return handle;
}

int open(const char *path, int flags, ...) {
  int mode = 0;
  if ((flags & _O_CREAT) != 0) {
    va_list args;
    va_start(args, flags);
    mode = va_arg(args, int);
    va_end(args);
  }
  install_quiet_handler();
  wchar_t *wide = shiba_win_path(strcmp(path, "/dev/null") == 0 ? "NUL" : path);
  if (wide == NULL) {
    return -1;
  }
  int access_mode = flags & 3;
  DWORD access = access_mode == _O_RDONLY ? GENERIC_READ
                 : access_mode == _O_WRONLY ? GENERIC_WRITE
                                            : GENERIC_READ | GENERIC_WRITE;
  if ((flags & _O_APPEND) != 0 && access_mode != _O_RDONLY) {
    // Append at the OS level, as Rust does: no right to write at an offset.
    access = (access & ~(DWORD)GENERIC_WRITE) | FILE_APPEND_DATA | FILE_WRITE_ATTRIBUTES |
             FILE_WRITE_EA | READ_CONTROL | SYNCHRONIZE;
  }
  DWORD disposition;
  if ((flags & _O_CREAT) != 0) {
    disposition = (flags & _O_EXCL) != 0   ? CREATE_NEW
                  : (flags & _O_TRUNC) != 0 ? CREATE_ALWAYS
                                            : OPEN_ALWAYS;
  } else {
    disposition = (flags & _O_TRUNC) != 0 ? TRUNCATE_EXISTING : OPEN_EXISTING;
  }
  if (disposition == TRUNCATE_EXISTING && access_mode == _O_RDONLY) {
    access |= GENERIC_WRITE;
  }
  DWORD attributes = FILE_ATTRIBUTE_NORMAL;
  if ((flags & _O_CREAT) != 0 && (mode & 0222) == 0) {
    attributes = FILE_ATTRIBUTE_READONLY;
  }
  // Backup semantics let a directory open for reading, as on Unix.
  DWORD extra = access_mode == _O_RDONLY ? FILE_FLAG_BACKUP_SEMANTICS : 0;
  HANDLE handle =
      (flags & SHIBA_O_NOFOLLOW) != 0
          ? open_no_link(wide, access, disposition, attributes | extra)
          : CreateFileW(wide, access, SHARE_ANY, NULL, disposition, attributes | extra, NULL);
  free(wide);
  if (handle == INVALID_HANDLE_VALUE) {
    return shiba_win_fail();
  }
  int fd = _open_osfhandle((intptr_t)handle, _O_BINARY | _O_NOINHERIT | (flags & _O_APPEND));
  if (fd < 0) {
    CloseHandle(handle);
    errno = EMFILE;
    return -1;
  }
  return fd;
}

int fcntl(int fd, int cmd, ...) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  switch (cmd) {
  case F_GETFD:
    return FD_CLOEXEC;
  case F_SETFD:
  case F_SETFL:
    return 0;
  case F_GETFL:
    return 0;
  case F_DUPFD:
  case F_DUPFD_CLOEXEC: {
    va_list args;
    va_start(args, cmd);
    int minimum = va_arg(args, int);
    va_end(args);
    // The lowest free descriptor at or above `minimum`: dup until one is, and
    // close the ones that came out lower.
    int held[64];
    int count = 0;
    int got = -1;
    for (;;) {
      int copy = _dup(fd);
      if (copy < 0) {
        break;
      }
      if (copy >= minimum) {
        got = copy;
        break;
      }
      if (count == 64) {
        _close(copy);
        errno = EMFILE;
        break;
      }
      held[count++] = copy;
    }
    while (count > 0) {
      _close(held[--count]);
    }
    return got;
  }
  default:
    errno = EINVAL;
    return -1;
  }
}

// ---- poll ---------------------------------------------------------------------

// The events `fd` has now among `events`.
static short ready_events(int fd, short events) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return POLLNVAL;
  }
  short ready = (short)(events & POLLOUT);
  if ((events & POLLIN) == 0) {
    return ready;
  }
  switch (GetFileType(handle)) {
  case FILE_TYPE_PIPE: {
    DWORD available = 0;
    if (PeekNamedPipe(handle, NULL, 0, NULL, &available, NULL)) {
      if (available > 0) {
        ready |= POLLIN;
      }
    } else {
      // The writer is gone: a read would return end of file.
      ready |= POLLIN | POLLHUP;
    }
    break;
  }
  case FILE_TYPE_CHAR: {
    if (in_pos != in_len) {
      ready |= POLLIN;
    } else if (GetConsoleMode(handle, &(DWORD){0})) {
      INPUT_RECORD records[32];
      DWORD count = 0;
      if (PeekConsoleInputW(handle, records, 32, &count)) {
        for (DWORD i = 0; i < count; i++) {
          if (record_is_text(&records[i])) {
            ready |= POLLIN;
            break;
          }
        }
        if (!(ready & POLLIN) && count > 0 && InterlockedOr(&raw_now, 0)) {
          drain_skipped_records(handle);
        }
      }
    } else {
      ready |= POLLIN;
    }
    break;
  }
  default:
    ready |= POLLIN;
  }
  return ready;
}

int poll(struct pollfd *fds, nfds_t count, int timeout_ms) {
  ULONGLONG deadline = timeout_ms < 0 ? 0 : GetTickCount64() + (ULONGLONG)timeout_ms;
  DWORD nap = 1;
  for (;;) {
    int ready = 0;
    for (nfds_t i = 0; i < count; i++) {
      fds[i].revents = fds[i].fd < 0 ? 0 : ready_events(fds[i].fd, fds[i].events);
      if (fds[i].revents != 0) {
        ready++;
      }
    }
    if (ready > 0 || timeout_ms == 0) {
      return ready;
    }
    if (timeout_ms > 0) {
      ULONGLONG now = GetTickCount64();
      if (now >= deadline) {
        return 0;
      }
      if (deadline - now < nap) {
        nap = (DWORD)(deadline - now);
      }
    }
    Sleep(nap);
    if (nap < 10) {
      nap++;
    }
  }
}

// ---- terminal -----------------------------------------------------------------

int shiba_win_tty_size(int fd, int *rows, int *cols) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  CONSOLE_SCREEN_BUFFER_INFO info;
  BOOL ok = GetConsoleScreenBufferInfo(handle, &info);
  if (!ok && is_console(handle)) {
    // An input handle: the size is the screen buffer's, through CONOUT$.
    HANDLE out = CreateFileW(L"CONOUT$", GENERIC_READ | GENERIC_WRITE,
                             FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING, 0, NULL);
    if (out != INVALID_HANDLE_VALUE) {
      ok = GetConsoleScreenBufferInfo(out, &info);
      CloseHandle(out);
    }
  }
  if (!ok) {
    errno = ENOTTY;
    return -1;
  }
  *rows = info.srWindow.Bottom - info.srWindow.Top + 1;
  *cols = info.srWindow.Right - info.srWindow.Left + 1;
  return 0;
}

// ---- raw mode -------------------------------------------------------------
//
// The console's counterpart of cfmakeraw: input without line editing, echo or
// Ctrl-C processing (Ctrl-C arrives as 0x03), with keys as the VT sequences a
// Unix tty sends (ENABLE_VIRTUAL_TERMINAL_INPUT); output that interprets VT
// escapes and does not turn LF into CR LF (OPOST off). Quick Edit is off so a
// click does not pause the program's output. A raw input descriptor also makes
// the screen buffer raw (a TUI reads stdin raw and writes escapes to stdout);
// a raw output descriptor only its own half. Each half is saved and restored
// on its own, through handles of its own, so closing fd 0 or 1 first is safe.

typedef struct {
  HANDLE handle; // NULL: not raw
  DWORD saved;
  int fd;        // the descriptor whose `raw` set it
} raw_half;

static SRWLOCK raw_lock = SRWLOCK_INIT;
static raw_half raw_input;
static raw_half raw_output;

static HANDLE duplicate(HANDLE handle) {
  HANDLE copy = NULL;
  if (!DuplicateHandle(GetCurrentProcess(), handle, GetCurrentProcess(), &copy, 0, FALSE,
                       DUPLICATE_SAME_ACCESS)) {
    return NULL;
  }
  return copy;
}

// The output half on `out` (owned by the caller until it is taken). 0, or the
// Win32 error.
static DWORD raw_output_on(HANDLE out, int fd) {
  DWORD mode;
  if (!GetConsoleMode(out, &mode)) {
    return GetLastError();
  }
  DWORD raw = mode | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
  // Consoles before Windows 10 1709 refuse DISABLE_NEWLINE_AUTO_RETURN: VT
  // without it beats no VT at all.
  if (!SetConsoleMode(out, raw | DISABLE_NEWLINE_AUTO_RETURN) && !SetConsoleMode(out, raw)) {
    return GetLastError();
  }
  raw_output.handle = out;
  raw_output.saved = mode;
  raw_output.fd = fd;
  return 0;
}

int shiba_win_tty_raw(int fd) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  DWORD mode;
  if (!GetConsoleMode(handle, &mode)) {
    errno = ENOTTY;
    return -1;
  }
  CONSOLE_SCREEN_BUFFER_INFO info;
  int is_output = GetConsoleScreenBufferInfo(handle, &info) != 0;
  AcquireSRWLockExclusive(&raw_lock);
  DWORD error = 0;
  if (is_output) {
    if (raw_output.handle == NULL) {
      HANDLE out = duplicate(handle);
      error = out == NULL ? GetLastError() : raw_output_on(out, fd);
      if (error != 0 && out != NULL) {
        CloseHandle(out);
      }
    }
  } else if (raw_input.handle == NULL) {
    HANDLE in = duplicate(handle);
    // Quick Edit is left as the user set it: in the classic console it is how text is
    // selected and copied, and how right-click pastes. (A selection pauses output until it
    // ends, as for any console program.)
    DWORD raw = (mode & ~(DWORD)(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT |
                                 ENABLE_WINDOW_INPUT)) |
                ENABLE_EXTENDED_FLAGS | ENABLE_VIRTUAL_TERMINAL_INPUT;
    if (in == NULL || !SetConsoleMode(in, raw)) {
      error = GetLastError();
      if (in != NULL) {
        CloseHandle(in);
      }
    } else {
      raw_input.handle = in;
      raw_input.saved = mode;
      raw_input.fd = fd;
      InterlockedExchange(&raw_now, 1);
      // The screen buffer too, through CONOUT$: stdout may be redirected. Best
      // effort: raw input without VT output is still raw input.
      if (raw_output.handle == NULL) {
        HANDLE out = CreateFileW(L"CONOUT$", GENERIC_READ | GENERIC_WRITE,
                                 FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING, 0, NULL);
        if (out != INVALID_HANDLE_VALUE && raw_output_on(out, fd) != 0) {
          CloseHandle(out);
        }
      }
    }
  }
  ReleaseSRWLockExclusive(&raw_lock);
  if (error != 0) {
    errno = shiba_win_errno(error);
    return -1;
  }
  return 0;
}

// Put one half back; 0, or the Win32 error.
static DWORD restore_half(raw_half *half, int input) {
  if (half->handle == NULL) {
    return 0;
  }
  DWORD error = 0;
  DWORD saved = half->saved;
  if (input) {
    // TCSAFLUSH's half: input typed for the program is not left for the shell.
    (void)FlushConsoleInputBuffer(half->handle);
    // Quick Edit only comes back with ENABLE_EXTENDED_FLAGS beside it.
    if (saved & ENABLE_QUICK_EDIT_MODE) {
      saved |= ENABLE_EXTENDED_FLAGS;
    }
  }
  if (!SetConsoleMode(half->handle, saved)) {
    error = GetLastError();
  }
  CloseHandle(half->handle);
  half->handle = NULL;
  return error;
}

int shiba_win_tty_restore(int fd) {
  AcquireSRWLockExclusive(&raw_lock);
  DWORD error = 0;
  if (raw_input.handle != NULL && raw_input.fd == fd) {
    error = restore_half(&raw_input, 1);
    InterlockedExchange(&raw_now, 0);
    AcquireSRWLockExclusive(&input_lock);
    in_pos = in_len = 0;
    ReleaseSRWLockExclusive(&input_lock);
  }
  if (raw_output.handle != NULL && raw_output.fd == fd) {
    DWORD out_error = restore_half(&raw_output, 0);
    if (error == 0) {
      error = out_error;
    }
  }
  ReleaseSRWLockExclusive(&raw_lock);
  if (error != 0) {
    errno = shiba_win_errno(error);
    return -1;
  }
  return 0;
}

void shiba_win_tty_restore_all(void) {
  AcquireSRWLockExclusive(&raw_lock);
  if (raw_input.handle != NULL) {
    (void)restore_half(&raw_input, 1);
    InterlockedExchange(&raw_now, 0);
  }
  (void)restore_half(&raw_output, 0);
  ReleaseSRWLockExclusive(&raw_lock);
}

int ioctl(int fd, unsigned long request, ...) {
  if (request == TIOCGWINSZ) {
    va_list args;
    va_start(args, request);
    struct winsize *size = va_arg(args, struct winsize *);
    va_end(args);
    int rows, cols;
    if (shiba_win_tty_size(fd, &rows, &cols) != 0) {
      return -1;
    }
    memset(size, 0, sizeof *size);
    size->ws_row = (unsigned short)rows;
    size->ws_col = (unsigned short)cols;
    return 0;
  }
  errno = ENOTTY;
  return -1;
}

int tcgetattr(int fd, struct termios *term) {
  (void)fd;
  (void)term;
  errno = ENOTTY;
  return -1;
}

int tcsetattr(int fd, int action, const struct termios *term) {
  (void)fd;
  (void)action;
  (void)term;
  errno = ENOTTY;
  return -1;
}
