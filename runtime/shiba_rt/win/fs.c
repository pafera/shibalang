// The file system on Win32 (docs/windows.md): POSIX stat, directory
// listing, links, times, locks and mappings over the W APIs. Paths are UTF-8;
// every conversion is `shiba_win_path`/`shiba_win_utf8`. Declarations:
// win/include/sys/stat.h, dirent.h, stdlib.h (realpath), unistd.h, sys/file.h,
// sys/mman.h, sys/statvfs.h.

#define _CRT_DECLARE_NONSTDC_NAMES 0
#define _CRT_SECURE_NO_WARNINGS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winioctl.h>

#include <errno.h>
#include <limits.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>

#include <dirent.h>
#include <fcntl.h>
#include <sys/file.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <unistd.h>

#include "shiba_win.h"

#ifndef SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE
#define SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE 0x2
#endif
#ifndef FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
#define FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS 0x00400000
#endif

#define SHARE_ALL (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
// Symbolic links and junctions carry a name surrogate tag.
#define NAME_SURROGATE_TAG 0x20000000u

// ---- times --------------------------------------------------------------------

#define EPOCH_TICKS 116444736000000000LL

static void ticks_to_timespec(long long ticks, struct timespec *out) {
  long long since = ticks - EPOCH_TICKS;
  long long sec = since / 10000000;
  long long rest = since % 10000000;
  if (rest < 0) {
    rest += 10000000;
    sec--;
  }
  out->tv_sec = (time_t)sec;
  out->tv_nsec = (long)(rest * 100);
}

static long long filetime_ticks(FILETIME ft) {
  return (long long)(((unsigned long long)ft.dwHighDateTime << 32) | ft.dwLowDateTime);
}

static long long timespec_ticks(const struct timespec *ts) {
  return (long long)ts->tv_sec * 10000000 + ts->tv_nsec / 100 + EPOCH_TICKS;
}

static FILETIME ticks_filetime(long long ticks) {
  FILETIME ft;
  ft.dwLowDateTime = (DWORD)((unsigned long long)ticks & 0xFFFFFFFFu);
  ft.dwHighDateTime = (DWORD)((unsigned long long)ticks >> 32);
  return ft;
}

// ---- stat ---------------------------------------------------------------------

// Fill `out` from a disk handle's information. `tag` is the reparse tag (0
// when the entry is not a reparse point); `as_link` says to report a name
// surrogate as a symbolic link.
static void fill_stat(const BY_HANDLE_FILE_INFORMATION *info, DWORD tag, int as_link,
                      struct stat *out) {
  memset(out, 0, sizeof *out);
  out->st_dev = info->dwVolumeSerialNumber;
  out->st_ino = ((unsigned long long)info->nFileIndexHigh << 32) | info->nFileIndexLow;
  out->st_nlink = info->nNumberOfLinks;
  out->st_size = (long long)(((unsigned long long)info->nFileSizeHigh << 32) | info->nFileSizeLow);
  out->st_blksize = 4096;
  out->st_blocks = (out->st_size + 511) / 512;
  DWORD attrs = info->dwFileAttributes;
  if (as_link && (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 && (tag & NAME_SURROGATE_TAG) != 0) {
    out->st_mode = S_IFLNK | 0777;
    out->st_size = 0;
    out->st_blocks = 0;
  } else if ((attrs & FILE_ATTRIBUTE_DIRECTORY) != 0) {
    out->st_mode = S_IFDIR | 0755;
  } else {
    out->st_mode = S_IFREG | ((attrs & FILE_ATTRIBUTE_READONLY) != 0 ? 0444 : 0644);
  }
  ticks_to_timespec(filetime_ticks(info->ftLastWriteTime), &out->st_mtim);
  ticks_to_timespec(filetime_ticks(info->ftLastAccessTime), &out->st_atim);
  // Windows has no change time apart from the write time.
  out->st_ctim = out->st_mtim;
  ticks_to_timespec(filetime_ticks(info->ftCreationTime), &out->st_birthtim);
}

static int stat_handle(HANDLE handle, int as_link, struct stat *out) {
  BY_HANDLE_FILE_INFORMATION info;
  if (!GetFileInformationByHandle(handle, &info)) {
    return shiba_win_fail();
  }
  DWORD tag = 0;
  if ((info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0) {
    FILE_ATTRIBUTE_TAG_INFO tag_info;
    if (GetFileInformationByHandleEx(handle, FileAttributeTagInfo, &tag_info, sizeof tag_info)) {
      tag = tag_info.ReparseTag;
    }
  }
  fill_stat(&info, tag, as_link, out);
  return 0;
}

static int stat_path(const char *path, int follow, struct stat *out) {
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return -1;
  }
  DWORD flags = FILE_FLAG_BACKUP_SEMANTICS | (follow ? 0 : FILE_FLAG_OPEN_REPARSE_POINT);
  HANDLE handle = CreateFileW(wide, FILE_READ_ATTRIBUTES, SHARE_ALL, NULL, OPEN_EXISTING, flags, NULL);
  if (handle == INVALID_HANDLE_VALUE) {
    DWORD error = GetLastError();
    // Files the system holds exclusively (pagefile.sys) still list.
    WIN32_FILE_ATTRIBUTE_DATA data;
    if (error == ERROR_SHARING_VIOLATION && GetFileAttributesExW(wide, GetFileExInfoStandard, &data)) {
      BY_HANDLE_FILE_INFORMATION info;
      memset(&info, 0, sizeof info);
      info.dwFileAttributes = data.dwFileAttributes;
      info.ftCreationTime = data.ftCreationTime;
      info.ftLastAccessTime = data.ftLastAccessTime;
      info.ftLastWriteTime = data.ftLastWriteTime;
      info.nFileSizeHigh = data.nFileSizeHigh;
      info.nFileSizeLow = data.nFileSizeLow;
      info.nNumberOfLinks = 1;
      free(wide);
      fill_stat(&info, 0, 0, out);
      return 0;
    }
    free(wide);
    errno = shiba_win_errno(error);
    return -1;
  }
  free(wide);
  int rc = stat_handle(handle, !follow, out);
  CloseHandle(handle);
  return rc;
}

int stat(const char *path, struct stat *out) { return stat_path(path, 1, out); }

int lstat(const char *path, struct stat *out) { return stat_path(path, 0, out); }

int fstat(int fd, struct stat *out) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  switch (GetFileType(handle)) {
  case FILE_TYPE_DISK:
    return stat_handle(handle, 0, out);
  case FILE_TYPE_PIPE:
    memset(out, 0, sizeof *out);
    out->st_mode = S_IFIFO | 0600;
    out->st_nlink = 1;
    return 0;
  case FILE_TYPE_CHAR:
    memset(out, 0, sizeof *out);
    out->st_mode = S_IFCHR | 0620;
    out->st_nlink = 1;
    return 0;
  default:
    errno = EBADF;
    return -1;
  }
}

// ---- names --------------------------------------------------------------------

int mkdir(const char *path, mode_t mode) {
  (void)mode;
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return -1;
  }
  BOOL ok = CreateDirectoryW(wide, NULL);
  free(wide);
  return ok ? 0 : shiba_win_fail();
}

int rmdir(const char *path) {
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return -1;
  }
  BOOL ok = RemoveDirectoryW(wide);
  free(wide);
  return ok ? 0 : shiba_win_fail();
}

int shiba_win_unlink(const char *path) {
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return -1;
  }
  DWORD attrs = GetFileAttributesW(wide);
  BOOL ok;
  if (attrs == INVALID_FILE_ATTRIBUTES) {
    ok = FALSE;
  } else if ((attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 && (attrs & FILE_ATTRIBUTE_REPARSE_POINT) == 0) {
    // A real directory: `unlink` refuses it, as on Linux.
    free(wide);
    errno = EISDIR;
    return -1;
  } else if ((attrs & FILE_ATTRIBUTE_DIRECTORY) != 0) {
    // A directory link goes with `RemoveDirectory`.
    ok = RemoveDirectoryW(wide);
  } else {
    if ((attrs & FILE_ATTRIBUTE_READONLY) != 0) {
      SetFileAttributesW(wide, attrs & ~(DWORD)FILE_ATTRIBUTE_READONLY);
    }
    ok = DeleteFileW(wide);
    if (!ok && (attrs & FILE_ATTRIBUTE_READONLY) != 0) {
      DWORD error = GetLastError();
      SetFileAttributesW(wide, attrs);
      SetLastError(error);
    }
  }
  DWORD error = ok ? 0 : GetLastError();
  free(wide);
  if (!ok) {
    errno = shiba_win_errno(error);
    return -1;
  }
  return 0;
}

static int move(const char *from, const char *to, DWORD flags) {
  wchar_t *a = shiba_win_path(from);
  wchar_t *b = a == NULL ? NULL : shiba_win_path(to);
  if (a == NULL || b == NULL) {
    free(a);
    return -1;
  }
  BOOL ok = MoveFileExW(a, b, flags);
  DWORD error = ok ? 0 : GetLastError();
  free(a);
  free(b);
  if (!ok) {
    // An existing destination under no-replace is EEXIST.
    errno = error == ERROR_ALREADY_EXISTS ? EEXIST : shiba_win_errno(error);
    return -1;
  }
  return 0;
}

// `rename` over a file another process (or thread) holds open: `MoveFileEx`
// refuses it (ERROR_ACCESS_DENIED), but the POSIX-semantics rename replaces the
// name at once and leaves the open handles on the old file, as Rust's `std`
// does. Not every file system has it, so a failure falls back to `MoveFileEx`.
static DWORD rename_posix(const char *from, const char *to) {
  wchar_t *a = shiba_win_path(from);
  wchar_t *b = a == NULL ? NULL : shiba_win_path(to);
  if (a == NULL || b == NULL) {
    free(a);
    return ERROR_NOT_ENOUGH_MEMORY;
  }
  HANDLE handle = CreateFileW(a, DELETE | SYNCHRONIZE,
                              FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL,
                              OPEN_EXISTING,
                              FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, NULL);
  free(a);
  if (handle == INVALID_HANDLE_VALUE) {
    DWORD error = GetLastError();
    free(b);
    return error;
  }
  size_t bytes = wcslen(b) * sizeof(wchar_t);
  FILE_RENAME_INFO *info = calloc(1, sizeof(FILE_RENAME_INFO) + bytes);
  DWORD error = ERROR_NOT_ENOUGH_MEMORY;
  if (info != NULL) {
    info->Flags = FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
    info->FileNameLength = (DWORD)bytes;
    memcpy(info->FileName, b, bytes);
    error = SetFileInformationByHandle(handle, FileRenameInfoEx, info,
                                       (DWORD)(sizeof(FILE_RENAME_INFO) + bytes))
                ? 0
                : GetLastError();
    free(info);
  }
  CloseHandle(handle);
  free(b);
  return error;
}

int shiba_win_rename(const char *from, const char *to) {
  DWORD error = rename_posix(from, to);
  if (error == 0) {
    return 0;
  }
  // A directory over a non-empty one is ENOTEMPTY, as in Rust, not the
  // access error `MoveFileEx` would give.
  if (error == ERROR_DIR_NOT_EMPTY) {
    errno = ENOTEMPTY;
    return -1;
  }
  return move(from, to, MOVEFILE_REPLACE_EXISTING);
}

int shiba_win_rename_noreplace(const char *from, const char *to) {
  return move(from, to, 0);
}

int link(const char *from, const char *to) {
  wchar_t *a = shiba_win_path(from);
  wchar_t *b = a == NULL ? NULL : shiba_win_path(to);
  if (a == NULL || b == NULL) {
    free(a);
    return -1;
  }
  BOOL ok = CreateHardLinkW(b, a, NULL);
  DWORD error = ok ? 0 : GetLastError();
  free(a);
  free(b);
  if (!ok) {
    errno = shiba_win_errno(error);
    return -1;
  }
  return 0;
}

static int is_separator(wchar_t c) { return c == L'\\' || c == L'/'; }

// Whether `target` (as a link at `link` would read it) names a directory.
static int target_is_directory(const wchar_t *link, const wchar_t *target) {
  wchar_t *full = NULL;
  int absolute = is_separator(target[0]) || (target[0] != 0 && target[1] == L':');
  if (!absolute) {
    size_t dir = wcslen(link);
    while (dir > 0 && !is_separator(link[dir - 1])) {
      dir--;
    }
    full = malloc((dir + wcslen(target) + 1) * sizeof(wchar_t));
    if (full == NULL) {
      return 0;
    }
    memcpy(full, link, dir * sizeof(wchar_t));
    wcscpy(full + dir, target);
  }
  DWORD attrs = GetFileAttributesW(full != NULL ? full : target);
  free(full);
  return attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
}

int symlink(const char *target, const char *path) {
  wchar_t *to = shiba_win_path(target);
  wchar_t *name = to == NULL ? NULL : shiba_win_path(path);
  if (to == NULL || name == NULL) {
    free(to);
    return -1;
  }
  // The link's target is read with `\`: a `/` in it does not resolve.
  for (wchar_t *c = to; *c != 0; c++) {
    if (*c == L'/') {
      *c = L'\\';
    }
  }
  DWORD flags = target_is_directory(name, to) ? SYMBOLIC_LINK_FLAG_DIRECTORY : 0;
  BOOLEAN ok = CreateSymbolicLinkW(name, to, flags | SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE);
  if (!ok && GetLastError() == ERROR_INVALID_PARAMETER) {
    // A Windows that predates the unprivileged flag.
    ok = CreateSymbolicLinkW(name, to, flags);
  }
  DWORD error = ok ? 0 : GetLastError();
  free(to);
  free(name);
  if (!ok) {
    errno = shiba_win_errno(error);
    return -1;
  }
  return 0;
}

typedef struct {
  ULONG ReparseTag;
  USHORT ReparseDataLength;
  USHORT Reserved;
  union {
    struct {
      USHORT SubstituteNameOffset;
      USHORT SubstituteNameLength;
      USHORT PrintNameOffset;
      USHORT PrintNameLength;
      ULONG Flags;
      WCHAR PathBuffer[1];
    } SymbolicLink;
    struct {
      USHORT SubstituteNameOffset;
      USHORT SubstituteNameLength;
      USHORT PrintNameOffset;
      USHORT PrintNameLength;
      WCHAR PathBuffer[1];
    } MountPoint;
  } u;
} reparse_buffer;

ssize_t readlink(const char *path, char *buffer, size_t cap) {
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return -1;
  }
  HANDLE handle = CreateFileW(wide, FILE_READ_ATTRIBUTES, SHARE_ALL, NULL, OPEN_EXISTING,
                              FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, NULL);
  free(wide);
  if (handle == INVALID_HANDLE_VALUE) {
    return shiba_win_fail();
  }
  union {
    reparse_buffer data;
    char bytes[MAXIMUM_REPARSE_DATA_BUFFER_SIZE];
  } *raw = malloc(sizeof *raw);
  if (raw == NULL) {
    CloseHandle(handle);
    errno = ENOMEM;
    return -1;
  }
  DWORD got = 0;
  BOOL ok = DeviceIoControl(handle, FSCTL_GET_REPARSE_POINT, NULL, 0, raw, sizeof *raw, &got, NULL);
  DWORD error = ok ? 0 : GetLastError();
  CloseHandle(handle);
  if (!ok) {
    free(raw);
    // Not a reparse point: not a link.
    errno = error == ERROR_NOT_A_REPARSE_POINT ? EINVAL : shiba_win_errno(error);
    return -1;
  }
  const WCHAR *name;
  size_t units;
  // Header is tag, data length, reserved; the name fields must lie in both the
  // declared data and the bytes returned.
  const size_t head = offsetof(reparse_buffer, u);
  size_t avail = got < head ? 0 : got - head;
  if (avail > raw->data.ReparseDataLength) {
    avail = raw->data.ReparseDataLength;
  }
  if (raw->data.ReparseTag == IO_REPARSE_TAG_SYMLINK) {
    const size_t fixed = offsetof(reparse_buffer, u.SymbolicLink.PathBuffer) - head;
    USHORT off = raw->data.u.SymbolicLink.PrintNameLength != 0
                     ? raw->data.u.SymbolicLink.PrintNameOffset
                     : raw->data.u.SymbolicLink.SubstituteNameOffset;
    USHORT len = raw->data.u.SymbolicLink.PrintNameLength != 0
                     ? raw->data.u.SymbolicLink.PrintNameLength
                     : raw->data.u.SymbolicLink.SubstituteNameLength;
    if (avail < fixed || (off & 1) || (len & 1) || (size_t)off + len > avail - fixed) {
      free(raw);
      errno = EINVAL;
      return -1;
    }
    name = raw->data.u.SymbolicLink.PathBuffer + off / sizeof(WCHAR);
    units = len / sizeof(WCHAR);
  } else if (raw->data.ReparseTag == IO_REPARSE_TAG_MOUNT_POINT) {
    const size_t fixed = offsetof(reparse_buffer, u.MountPoint.PathBuffer) - head;
    USHORT off = raw->data.u.MountPoint.SubstituteNameOffset;
    USHORT len = raw->data.u.MountPoint.SubstituteNameLength;
    if (avail < fixed || (off & 1) || (len & 1) || (size_t)off + len > avail - fixed) {
      free(raw);
      errno = EINVAL;
      return -1;
    }
    name = raw->data.u.MountPoint.PathBuffer + off / sizeof(WCHAR);
    units = len / sizeof(WCHAR);
  } else {
    free(raw);
    errno = EINVAL;
    return -1;
  }
  // The NT form `\??\C:\x` is `C:\x` to a program.
  if (units >= 4 && wcsncmp(name, L"\\??\\", 4) == 0) {
    name += 4;
    units -= 4;
  }
  char *utf8 = NULL;
  wchar_t *copy = malloc((units + 1) * sizeof(wchar_t));
  if (copy != NULL) {
    memcpy(copy, name, units * sizeof(wchar_t));
    copy[units] = 0;
    utf8 = shiba_win_utf8(copy);
    free(copy);
  }
  free(raw);
  if (utf8 == NULL) {
    errno = ENOMEM;
    return -1;
  }
  size_t n = strlen(utf8);
  if (n > cap) {
    n = cap;
  }
  memcpy(buffer, utf8, n);
  free(utf8);
  return (ssize_t)n;
}

char *realpath(const char *path, char *resolved) {
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return NULL;
  }
  HANDLE handle = CreateFileW(wide, FILE_READ_ATTRIBUTES, SHARE_ALL, NULL, OPEN_EXISTING,
                              FILE_FLAG_BACKUP_SEMANTICS, NULL);
  free(wide);
  if (handle == INVALID_HANDLE_VALUE) {
    shiba_win_fail();
    return NULL;
  }
  DWORD size = GetFinalPathNameByHandleW(handle, NULL, 0, VOLUME_NAME_DOS);
  wchar_t *full = size == 0 ? NULL : malloc(((size_t)size + 1) * sizeof(wchar_t));
  if (full == NULL) {
    DWORD error = GetLastError();
    CloseHandle(handle);
    if (size == 0) {
      errno = shiba_win_errno(error);
    } else {
      errno = ENOMEM;
    }
    return NULL;
  }
  DWORD length = GetFinalPathNameByHandleW(handle, full, size + 1, VOLUME_NAME_DOS);
  CloseHandle(handle);
  if (length == 0 || length > size) {
    free(full);
    errno = EIO;
    return NULL;
  }
  // `\\?\C:\x` is `C:\x` and `\\?\UNC\h\s` is `\\h\s`, when the short form
  // fits the old path limit (longer ones need the prefix).
  wchar_t *shown = full;
  if (wcsncmp(full, L"\\\\?\\UNC\\", 8) == 0) {
    if (length - 8 + 2 < MAX_PATH) {
      shown = full + 6;
      shown[0] = L'\\';
    }
  } else if (wcsncmp(full, L"\\\\?\\", 4) == 0 && full[5] == L':' && length - 4 < MAX_PATH) {
    shown = full + 4;
  }
  char *utf8 = shiba_win_utf8(shown);
  free(full);
  if (utf8 == NULL) {
    return NULL;
  }
  if (resolved == NULL) {
    return utf8;
  }
  if (strlen(utf8) >= PATH_MAX) {
    free(utf8);
    errno = ENAMETOOLONG;
    return NULL;
  }
  strcpy(resolved, utf8);
  free(utf8);
  return resolved;
}

char *getcwd(char *buffer, size_t cap) {
  DWORD size = GetCurrentDirectoryW(0, NULL);
  wchar_t *wide = size == 0 ? NULL : malloc(((size_t)size + 1) * sizeof(wchar_t));
  if (wide == NULL) {
    errno = size == 0 ? shiba_win_errno(GetLastError()) : ENOMEM;
    return NULL;
  }
  DWORD length = GetCurrentDirectoryW(size + 1, wide);
  if (length == 0 || length > size) {
    free(wide);
    errno = EIO;
    return NULL;
  }
  char *utf8 = shiba_win_utf8(wide);
  free(wide);
  if (utf8 == NULL) {
    return NULL;
  }
  if (buffer == NULL) {
    return utf8;
  }
  if (strlen(utf8) + 1 > cap) {
    free(utf8);
    errno = ERANGE;
    return NULL;
  }
  strcpy(buffer, utf8);
  free(utf8);
  return buffer;
}

int chdir(const char *path) {
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return -1;
  }
  BOOL ok = SetCurrentDirectoryW(wide);
  free(wide);
  return ok ? 0 : shiba_win_fail();
}

int access(const char *path, int mode) {
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return -1;
  }
  DWORD attrs = GetFileAttributesW(wide);
  free(wide);
  if (attrs == INVALID_FILE_ATTRIBUTES) {
    return shiba_win_fail();
  }
  // Write to a read-only file is refused; a read-only directory is not.
  if ((mode & W_OK) != 0 && (attrs & FILE_ATTRIBUTE_READONLY) != 0 &&
      (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0) {
    errno = EACCES;
    return -1;
  }
  return 0;
}

// ---- modes and times ------------------------------------------------------------

// Windows keeps one permission, read-only: the write bits map to it.
int chmod(const char *path, mode_t mode) {
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return -1;
  }
  DWORD attrs = GetFileAttributesW(wide);
  if (attrs == INVALID_FILE_ATTRIBUTES) {
    free(wide);
    return shiba_win_fail();
  }
  DWORD want = (mode & 0222) != 0 ? attrs & ~(DWORD)FILE_ATTRIBUTE_READONLY
                                  : attrs | FILE_ATTRIBUTE_READONLY;
  BOOL ok = want == attrs || SetFileAttributesW(wide, want == 0 ? FILE_ATTRIBUTE_NORMAL : want);
  free(wide);
  return ok ? 0 : shiba_win_fail();
}

int fchmod(int fd, mode_t mode) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  FILE_BASIC_INFO basic;
  if (!GetFileInformationByHandleEx(handle, FileBasicInfo, &basic, sizeof basic)) {
    return shiba_win_fail();
  }
  DWORD attrs = basic.FileAttributes;
  DWORD want = (mode & 0222) != 0 ? attrs & ~(DWORD)FILE_ATTRIBUTE_READONLY
                                  : attrs | FILE_ATTRIBUTE_READONLY;
  if (want == attrs) {
    return 0;
  }
  // Times of 0 are left alone.
  basic.CreationTime.QuadPart = 0;
  basic.LastAccessTime.QuadPart = 0;
  basic.LastWriteTime.QuadPart = 0;
  basic.ChangeTime.QuadPart = 0;
  basic.FileAttributes = want == 0 ? FILE_ATTRIBUTE_NORMAL : want;
  return SetFileInformationByHandle(handle, FileBasicInfo, &basic, sizeof basic) ? 0
                                                                                : shiba_win_fail();
}

mode_t umask(mode_t mask) {
  static volatile LONG current = 022;
  return (mode_t)InterlockedExchange(&current, (LONG)(mask & 0777));
}

// Set the times of `handle`; an omitted time stays.
static int set_times(HANDLE handle, const struct timespec times[2]) {
  FILETIME access, write;
  FILETIME *pa = NULL, *pw = NULL;
  FILETIME now;
  GetSystemTimePreciseAsFileTime(&now);
  if (times == NULL) {
    access = write = now;
    pa = &access;
    pw = &write;
  } else {
    if (times[0].tv_nsec == UTIME_NOW) {
      access = now;
      pa = &access;
    } else if (times[0].tv_nsec != UTIME_OMIT) {
      access = ticks_filetime(timespec_ticks(&times[0]));
      pa = &access;
    }
    if (times[1].tv_nsec == UTIME_NOW) {
      write = now;
      pw = &write;
    } else if (times[1].tv_nsec != UTIME_OMIT) {
      write = ticks_filetime(timespec_ticks(&times[1]));
      pw = &write;
    }
  }
  return SetFileTime(handle, NULL, pa, pw) ? 0 : shiba_win_fail();
}

int utimensat(int dirfd, const char *path, const struct timespec times[2], int flags) {
  if (dirfd != AT_FDCWD) {
    errno = ENOSYS;
    return -1;
  }
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return -1;
  }
  DWORD open = FILE_FLAG_BACKUP_SEMANTICS |
               ((flags & AT_SYMLINK_NOFOLLOW) != 0 ? FILE_FLAG_OPEN_REPARSE_POINT : 0);
  HANDLE handle = CreateFileW(wide, FILE_WRITE_ATTRIBUTES, SHARE_ALL, NULL, OPEN_EXISTING, open, NULL);
  free(wide);
  if (handle == INVALID_HANDLE_VALUE) {
    return shiba_win_fail();
  }
  int rc = set_times(handle, times);
  int saved = errno;
  CloseHandle(handle);
  errno = saved;
  return rc;
}

int futimens(int fd, const struct timespec times[2]) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  return set_times(handle, times);
}

int statvfs(const char *path, struct statvfs *out) {
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return -1;
  }
  DWORD attrs = GetFileAttributesW(wide);
  if (attrs == INVALID_FILE_ATTRIBUTES) {
    free(wide);
    return shiba_win_fail();
  }
  if ((attrs & FILE_ATTRIBUTE_DIRECTORY) == 0) {
    // A file: its directory is what the call takes.
    size_t at = wcslen(wide);
    while (at > 0 && !is_separator(wide[at - 1])) {
      at--;
    }
    if (at == 0) {
      wide[0] = L'.';
      wide[1] = 0;
    } else {
      wide[at] = 0;
    }
  }
  ULARGE_INTEGER available, total, free_bytes;
  BOOL ok = GetDiskFreeSpaceExW(wide, &available, &total, &free_bytes);
  free(wide);
  if (!ok) {
    return shiba_win_fail();
  }
  memset(out, 0, sizeof *out);
  out->f_bsize = 4096;
  out->f_frsize = 1;
  out->f_blocks = total.QuadPart;
  out->f_bfree = free_bytes.QuadPart;
  out->f_bavail = available.QuadPart;
  out->f_namemax = 255;
  return 0;
}

int flock(int fd, int op) {
  HANDLE handle = shiba_win_handle(fd);
  if (handle == NULL) {
    return -1;
  }
  OVERLAPPED range;
  memset(&range, 0, sizeof range);
  // A change of mode (or a repeat) is an unlock and a lock, as flock(2) does.
  UnlockFileEx(handle, 0, MAXDWORD, MAXDWORD, &range);
  if ((op & LOCK_UN) != 0) {
    return 0;
  }
  DWORD flags = ((op & LOCK_EX) != 0 ? LOCKFILE_EXCLUSIVE_LOCK : 0) |
                ((op & LOCK_NB) != 0 ? LOCKFILE_FAIL_IMMEDIATELY : 0);
  memset(&range, 0, sizeof range);
  if (!LockFileEx(handle, flags, 0, MAXDWORD, MAXDWORD, &range)) {
    DWORD error = GetLastError();
    errno = error == ERROR_LOCK_VIOLATION || error == ERROR_IO_PENDING ? EWOULDBLOCK
                                                                         : shiba_win_errno(error);
    return -1;
  }
  return 0;
}

// ---- directories ----------------------------------------------------------------

struct shiba_win_dir {
  HANDLE handle;
  WIN32_FIND_DATAW data;
  // `data` holds an entry not yet returned.
  int pending;
  // The listing has ended (an empty root has no `.` to start it).
  int finished;
  wchar_t *pattern;
  struct dirent entry;
};

static int start_listing(struct shiba_win_dir *dir) {
  dir->handle = FindFirstFileExW(dir->pattern, FindExInfoBasic, &dir->data, FindExSearchNameMatch,
                                 NULL, FIND_FIRST_EX_LARGE_FETCH);
  dir->pending = 0;
  dir->finished = 0;
  if (dir->handle == INVALID_HANDLE_VALUE) {
    DWORD error = GetLastError();
    if (error == ERROR_FILE_NOT_FOUND) {
      dir->finished = 1;
      return 0;
    }
    errno = shiba_win_errno(error);
    return -1;
  }
  dir->pending = 1;
  return 0;
}

DIR *opendir(const char *path) {
  wchar_t *wide = shiba_win_path(path);
  if (wide == NULL) {
    return NULL;
  }
  DWORD attrs = GetFileAttributesW(wide);
  if (attrs == INVALID_FILE_ATTRIBUTES) {
    free(wide);
    shiba_win_fail();
    return NULL;
  }
  if ((attrs & FILE_ATTRIBUTE_DIRECTORY) == 0) {
    free(wide);
    errno = ENOTDIR;
    return NULL;
  }
  size_t length = wcslen(wide);
  while (length > 0 && is_separator(wide[length - 1])) {
    length--;
  }
  struct shiba_win_dir *dir = calloc(1, sizeof *dir);
  wchar_t *pattern = malloc((length + 3) * sizeof(wchar_t));
  if (dir == NULL || pattern == NULL) {
    free(dir);
    free(pattern);
    free(wide);
    errno = ENOMEM;
    return NULL;
  }
  memcpy(pattern, wide, length * sizeof(wchar_t));
  pattern[length] = L'\\';
  pattern[length + 1] = L'*';
  pattern[length + 2] = 0;
  free(wide);
  dir->pattern = pattern;
  dir->handle = INVALID_HANDLE_VALUE;
  if (start_listing(dir) != 0) {
    int saved = errno;
    free(pattern);
    free(dir);
    errno = saved;
    return NULL;
  }
  return dir;
}

struct dirent *readdir(DIR *dir) {
  if (dir->finished) {
    errno = 0;
    return NULL;
  }
  if (dir->pending) {
    dir->pending = 0;
  } else if (!FindNextFileW(dir->handle, &dir->data)) {
    DWORD error = GetLastError();
    dir->finished = 1;
    errno = error == ERROR_NO_MORE_FILES ? 0 : shiba_win_errno(error);
    return NULL;
  }
  const WIN32_FIND_DATAW *data = &dir->data;
  int n = WideCharToMultiByte(CP_UTF8, 0, data->cFileName, -1, dir->entry.d_name,
                              (int)sizeof dir->entry.d_name, NULL, NULL);
  if (n == 0) {
    dir->entry.d_name[0] = 0;
  }
  dir->entry.d_ino = 0;
  if ((data->dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 &&
      (data->dwReserved0 & NAME_SURROGATE_TAG) != 0) {
    dir->entry.d_type = DT_LNK;
  } else if ((data->dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) {
    dir->entry.d_type = DT_DIR;
  } else {
    dir->entry.d_type = DT_REG;
  }
  return &dir->entry;
}

int closedir(DIR *dir) {
  if (dir == NULL) {
    errno = EBADF;
    return -1;
  }
  if (dir->handle != INVALID_HANDLE_VALUE) {
    FindClose(dir->handle);
  }
  free(dir->pattern);
  free(dir);
  return 0;
}

void rewinddir(DIR *dir) {
  if (dir->handle != INVALID_HANDLE_VALUE) {
    FindClose(dir->handle);
    dir->handle = INVALID_HANDLE_VALUE;
  }
  start_listing(dir);
}

// ---- memory maps ----------------------------------------------------------------

static DWORD page_protection(int prot, int shared_write) {
  if ((prot & PROT_EXEC) != 0) {
    return (prot & PROT_WRITE) != 0 ? PAGE_EXECUTE_READWRITE
           : (prot & PROT_READ) != 0 ? PAGE_EXECUTE_READ
                                     : PAGE_EXECUTE;
  }
  if ((prot & PROT_WRITE) != 0) {
    return shared_write ? PAGE_READWRITE : PAGE_READWRITE;
  }
  return (prot & PROT_READ) != 0 ? PAGE_READONLY : PAGE_NOACCESS;
}

void *mmap(void *addr, size_t len, int prot, int flags, int fd, off_t offset) {
  (void)addr;
  if (len == 0) {
    errno = EINVAL;
    return MAP_FAILED;
  }
  if ((flags & MAP_ANON) != 0) {
    // `MAP_NORESERVE` is address space only, as Linux and macOS overcommit:
    // Windows charges committed pages, so the user commits what it touches
    // (`shiba_win_commit`, the runtime's allocator).
    DWORD kind = (flags & MAP_NORESERVE) != 0 ? MEM_RESERVE : MEM_RESERVE | MEM_COMMIT;
    void *block = VirtualAlloc(NULL, len, kind, page_protection(prot, 0));
    if (block == NULL) {
      errno = shiba_win_errno(GetLastError());
      return MAP_FAILED;
    }
    return block;
  }
  HANDLE file = shiba_win_handle(fd);
  if (file == NULL) {
    return MAP_FAILED;
  }
  if ((prot & PROT_WRITE) != 0 && (flags & MAP_SHARED) != 0) {
    // A writable shared map would need the descriptor open for writing; only
    // read-only and copy-on-write maps are made.
    errno = ENOTSUP;
    return MAP_FAILED;
  }
  DWORD protect = (prot & PROT_WRITE) != 0 ? PAGE_WRITECOPY : PAGE_READONLY;
  HANDLE mapping = CreateFileMappingW(file, NULL, protect, 0, 0, NULL);
  if (mapping == NULL) {
    errno = shiba_win_errno(GetLastError());
    return MAP_FAILED;
  }
  DWORD access = (prot & PROT_WRITE) != 0 ? FILE_MAP_COPY : FILE_MAP_READ;
  void *view = MapViewOfFile(mapping, access, (DWORD)((unsigned long long)offset >> 32),
                             (DWORD)((unsigned long long)offset & 0xFFFFFFFFu), len);
  DWORD error = view == NULL ? GetLastError() : 0;
  // The view keeps the mapping alive.
  CloseHandle(mapping);
  if (view == NULL) {
    errno = shiba_win_errno(error);
    return MAP_FAILED;
  }
  return view;
}

int munmap(void *addr, size_t len) {
  (void)len;
  MEMORY_BASIC_INFORMATION info;
  if (VirtualQuery(addr, &info, sizeof info) == 0) {
    return shiba_win_fail();
  }
  if (info.Type == MEM_MAPPED || info.Type == MEM_IMAGE) {
    return UnmapViewOfFile(addr) ? 0 : shiba_win_fail();
  }
  return VirtualFree(addr, 0, MEM_RELEASE) ? 0 : shiba_win_fail();
}

int mprotect(void *addr, size_t len, int prot) {
  DWORD old;
  return VirtualProtect(addr, len, page_protection(prot, 0), &old) ? 0 : shiba_win_fail();
}

/// `MADV_DONTNEED` decommits: the pages go back to the OS and read as zero
/// once committed again (`shiba_win_commit`). Other advice is ignored.
int madvise(void *addr, size_t len, int advice) {
  if (advice == MADV_DONTNEED && len > 0) {
    return VirtualFree(addr, len, MEM_DECOMMIT) ? 0 : shiba_win_fail();
  }
  return 0;
}

/// Commit `len` bytes at `addr` in a `MAP_NORESERVE` region (pages already
/// committed stay as they are). 1 on success.
int shiba_win_commit(void *addr, size_t len) {
  return len == 0 || VirtualAlloc(addr, len, MEM_COMMIT, PAGE_READWRITE) != NULL;
}
