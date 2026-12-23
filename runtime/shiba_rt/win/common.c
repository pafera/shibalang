// UTF-8 <-> UTF-16 and Win32 error helpers for the Windows runtime
// (docs/windows.md). Declarations: win/include/shiba_win.h.

#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include <errno.h>
#include <stdlib.h>
#include <string.h>

#include "shiba_win.h"

// A path of MAX_PATH or more characters only works as `\\?\` + a full path with
// backslashes (Windows applies no normalisation to that form, and the app has
// no long-path manifest). Short paths stay as they are.
static wchar_t *long_path(wchar_t *wide, int n) {
  if (n < 240 || wcsncmp(wide, L"\\\\?\\", 4) == 0 || wcsncmp(wide, L"\\\\.\\", 4) == 0) {
    return wide;
  }
  DWORD need = GetFullPathNameW(wide, 0, NULL, NULL);
  if (need == 0) {
    return wide;
  }
  wchar_t *full = malloc(((size_t)need + 8) * sizeof *full);
  if (full == NULL) {
    return wide;
  }
  DWORD got = GetFullPathNameW(wide, need, full, NULL);
  if (got == 0 || got >= need) {
    free(full);
    return wide;
  }
  if (full[0] == L'\\' && full[1] == L'\\') {
    memmove(full + 8, full + 2, ((size_t)got - 1) * sizeof *full);
    memcpy(full, L"\\\\?\\UNC\\", 8 * sizeof *full);
  } else {
    memmove(full + 4, full, ((size_t)got + 1) * sizeof *full);
    memcpy(full, L"\\\\?\\", 4 * sizeof *full);
  }
  free(wide);
  return full;
}

wchar_t *shiba_win_wide_n(const char *utf8, size_t len) {
  if (len > INT_MAX) {
    errno = ENAMETOOLONG;
    return NULL;
  }
  int n = len == 0 ? 0
                   : MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, utf8, (int)len,
                                         NULL, 0);
  if (len != 0 && n == 0) {
    errno = EINVAL;
    return NULL;
  }
  wchar_t *wide = malloc(((size_t)n + 1) * sizeof *wide);
  if (wide == NULL) {
    errno = ENOMEM;
    return NULL;
  }
  if (n != 0) {
    MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, utf8, (int)len, wide, n);
  }
  wide[n] = 0;
  return wide;
}

wchar_t *shiba_win_wide(const char *utf8) {
  return shiba_win_wide_n(utf8, strlen(utf8));
}

wchar_t *shiba_win_path(const char *utf8) {
  wchar_t *wide = shiba_win_wide(utf8);
  return wide == NULL ? NULL : long_path(wide, (int)wcslen(wide));
}

char *shiba_win_utf8(const wchar_t *wide) {
  // Unpaired surrogates become U+FFFD, as Rust's `to_string_lossy` does.
  int n = WideCharToMultiByte(CP_UTF8, 0, wide, -1, NULL, 0, NULL, NULL);
  if (n == 0) {
    errno = EINVAL;
    return NULL;
  }
  char *utf8 = malloc((size_t)n);
  if (utf8 == NULL) {
    errno = ENOMEM;
    return NULL;
  }
  WideCharToMultiByte(CP_UTF8, 0, wide, -1, utf8, n, NULL, NULL);
  return utf8;
}

int shiba_win_errno(unsigned long error) {
  switch (error) {
  case ERROR_FILE_NOT_FOUND:
  case ERROR_PATH_NOT_FOUND:
  case ERROR_INVALID_DRIVE:
  case ERROR_BAD_NETPATH:
  case ERROR_BAD_NET_NAME:
  case ERROR_MOD_NOT_FOUND:
    return ENOENT;
  case ERROR_ACCESS_DENIED:
  case ERROR_NETWORK_ACCESS_DENIED:
  case ERROR_CANT_ACCESS_FILE:
    return EACCES;
  case ERROR_PRIVILEGE_NOT_HELD:
    return EPERM;
  case ERROR_ALREADY_EXISTS:
  case ERROR_FILE_EXISTS:
    return EEXIST;
  case ERROR_INVALID_HANDLE:
    return EBADF;
  case ERROR_NOT_ENOUGH_MEMORY:
  case ERROR_OUTOFMEMORY:
    return ENOMEM;
  case ERROR_INVALID_PARAMETER:
  case ERROR_INVALID_NAME:
  case ERROR_BAD_PATHNAME:
  case ERROR_NEGATIVE_SEEK:
    return EINVAL;
  case ERROR_DIR_NOT_EMPTY:
    return ENOTEMPTY;
  case ERROR_DIRECTORY:
    return ENOTDIR;
  case ERROR_BROKEN_PIPE:
  case ERROR_NO_DATA:
  case ERROR_PIPE_NOT_CONNECTED:
    return EPIPE;
  case ERROR_SHARING_VIOLATION:
  case ERROR_LOCK_VIOLATION:
  case ERROR_BUSY:
    return EBUSY;
  case ERROR_NOT_SAME_DEVICE:
    return EXDEV;
  case ERROR_DISK_FULL:
  case ERROR_HANDLE_DISK_FULL:
    return ENOSPC;
  case ERROR_FILENAME_EXCED_RANGE:
    return ENAMETOOLONG;
  case ERROR_NOT_SUPPORTED:
  case ERROR_CALL_NOT_IMPLEMENTED:
    return ENOSYS;
  case ERROR_TIMEOUT:
  case WAIT_TIMEOUT:
    return ETIMEDOUT;
  case ERROR_OPERATION_ABORTED:
    return EINTR;
  case ERROR_WRITE_PROTECT:
    return EROFS;
  case ERROR_CANT_RESOLVE_FILENAME:
    return ELOOP;
  case ERROR_TOO_MANY_OPEN_FILES:
    return EMFILE;
  case ERROR_IO_PENDING:
  case ERROR_NO_SYSTEM_RESOURCES:
    return EAGAIN;
  default:
    return EIO;
  }
}

int shiba_win_fail(void) {
  errno = shiba_win_errno(GetLastError());
  return -1;
}
