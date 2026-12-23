// `fs::remove_dir_all` on Win32, handle-relative like Rust's
// (sys/fs/windows/remove_dir_all.rs): every child is opened through its parent's
// handle (NtCreateFile, RootDirectory) without following a reparse point, and
// whether to descend is decided from the opened handle, so a symlink or
// junction swapped in mid-walk is deleted, never traversed (CVE-2022-21658).

#define _CRT_DECLARE_NONSTDC_NAMES 0
#define _CRT_SECURE_NO_WARNINGS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include <errno.h>
#include <stdlib.h>
#include <string.h>

#include "shiba_win.h"

#define SHARE_ALL (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
#define NAME_SURROGATE_TAG 0x20000000u

// NT declarations, ours so nothing depends on winternl.h.
typedef struct {
  USHORT Length;
  USHORT MaximumLength;
  PWSTR Buffer;
} rm_unicode;
typedef struct {
  ULONG Length;
  HANDLE RootDirectory;
  rm_unicode *ObjectName;
  ULONG Attributes;
  PVOID SecurityDescriptor;
  PVOID SecurityQualityOfService;
} rm_object_attributes;
typedef struct {
  union {
    LONG Status;
    PVOID Pointer;
  } u;
  ULONG_PTR Information;
} rm_io_status;
typedef LONG(NTAPI *rm_nt_create_file)(HANDLE *, ACCESS_MASK, rm_object_attributes *,
                                       rm_io_status *, LARGE_INTEGER *, ULONG, ULONG, ULONG,
                                       ULONG, PVOID, ULONG);
typedef ULONG(NTAPI *rm_status_to_dos)(LONG);

#define RM_FILE_OPEN 0x00000001u
#define RM_FILE_DIRECTORY_FILE 0x00000001u
#define RM_FILE_SYNCHRONOUS_IO_NONALERT 0x00000020u
#define RM_FILE_OPEN_FOR_BACKUP_INTENT 0x00004000u
#define RM_FILE_OPEN_REPARSE_POINT 0x00200000u

#define RM_STATUS_OBJECT_NAME_NOT_FOUND ((LONG)0xC0000034)
#define RM_STATUS_OBJECT_PATH_NOT_FOUND ((LONG)0xC000003A)
#define RM_STATUS_DELETE_PENDING ((LONG)0xC0000056)
#define RM_STATUS_NOT_A_DIRECTORY ((LONG)0xC0000103)

// FILE_INFO_BY_HANDLE_CLASS values, by number: older SDKs lack the Ex one.
#define RM_ATTRIBUTE_TAG_INFO 9
#define RM_ID_BOTH_DIRECTORY_INFO 10
#define RM_ID_BOTH_DIRECTORY_RESTART_INFO 11
#define RM_DISPOSITION_INFO 4
#define RM_DISPOSITION_INFO_EX 21

#define RM_DISPOSITION_DELETE 0x1u
#define RM_DISPOSITION_POSIX 0x2u
#define RM_DISPOSITION_IGNORE_READONLY 0x10u

// Retries of a directory that is still not empty (an entry pending deletion,
// or one created during the walk).
#define RM_RETRIES 10
#define RM_BUFFER 16384

typedef struct {
  rm_nt_create_file create;
  rm_status_to_dos to_dos;
} rm_nt;

typedef struct {
  HANDLE handle;
  int tries;
} rm_frame;

static int rm_nt_load(rm_nt *nt) {
  HMODULE ntdll = GetModuleHandleW(L"ntdll.dll");
  if (ntdll == NULL) {
    return 0;
  }
  nt->create = (rm_nt_create_file)(void (*)(void))GetProcAddress(ntdll, "NtCreateFile");
  nt->to_dos = (rm_status_to_dos)(void (*)(void))GetProcAddress(ntdll, "RtlNtStatusToDosError");
  return nt->create != NULL && nt->to_dos != NULL;
}

// 1 for a symlink or junction (a name-surrogate reparse point), 0 for a
// directory to descend into, 2 for anything else; -errno on failure.
static int rm_kind(HANDLE handle) {
  FILE_ATTRIBUTE_TAG_INFO info;
  if (!GetFileInformationByHandleEx(handle, (FILE_INFO_BY_HANDLE_CLASS)RM_ATTRIBUTE_TAG_INFO,
                                    &info, sizeof info)) {
    return -shiba_win_errno(GetLastError());
  }
  if ((info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) &&
      (info.ReparseTag & NAME_SURROGATE_TAG)) {
    return 1;
  }
  return (info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) ? 0 : 2;
}

// Mark the open `handle` for deletion: POSIX semantics (gone from the
// directory at once, read-only too), else the classic disposition. A Win32 error.
static DWORD rm_delete(HANDLE handle) {
  struct {
    ULONG Flags;
  } ex = {RM_DISPOSITION_DELETE | RM_DISPOSITION_POSIX | RM_DISPOSITION_IGNORE_READONLY};
  if (SetFileInformationByHandle(handle, (FILE_INFO_BY_HANDLE_CLASS)RM_DISPOSITION_INFO_EX, &ex,
                                 sizeof ex)) {
    return 0;
  }
  DWORD error = GetLastError();
  if (error != ERROR_NOT_SUPPORTED && error != ERROR_INVALID_FUNCTION &&
      error != ERROR_INVALID_PARAMETER) {
    return error;
  }
  FILE_DISPOSITION_INFO plain = {TRUE};
  if (SetFileInformationByHandle(handle, (FILE_INFO_BY_HANDLE_CLASS)RM_DISPOSITION_INFO, &plain,
                                 sizeof plain)) {
    return 0;
  }
  return GetLastError();
}

// Open `name` (`bytes` long) of `parent` itself, never a reparse target;
// listable when `as_dir`. 0 with `*out`, 1 when it is gone, or -errno.
static int rm_open(const rm_nt *nt, HANDLE parent, WCHAR *name, ULONG bytes, int as_dir,
                   HANDLE *out) {
  rm_unicode text = {(USHORT)bytes, (USHORT)bytes, name};
  rm_object_attributes attrs = {sizeof attrs, parent, &text, 0, NULL, NULL};
  rm_io_status io;
  memset(&io, 0, sizeof io);
  ACCESS_MASK access = DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
  ULONG options =
      RM_FILE_OPEN_REPARSE_POINT | RM_FILE_SYNCHRONOUS_IO_NONALERT | RM_FILE_OPEN_FOR_BACKUP_INTENT;
  if (as_dir) {
    access |= FILE_LIST_DIRECTORY;
    options |= RM_FILE_DIRECTORY_FILE;
  }
  LONG status =
      nt->create(out, access, &attrs, &io, NULL, 0, SHARE_ALL, RM_FILE_OPEN, options, NULL, 0);
  if (status >= 0) {
    return 0;
  }
  if (status == RM_STATUS_OBJECT_NAME_NOT_FOUND || status == RM_STATUS_OBJECT_PATH_NOT_FOUND ||
      status == RM_STATUS_DELETE_PENDING) {
    return 1;
  }
  if (status == RM_STATUS_NOT_A_DIRECTORY) {
    return -ENOTDIR;
  }
  return -shiba_win_errno(nt->to_dos(status));
}

// Open the entry `name` of `parent` and classify it by the handle: 0 with a
// listable `*out` to descend into, 2 with `*out` to delete, 1 when it is gone,
// or -errno. Rechecked after a reopen, so a swap between opens is seen.
static int rm_child(const rm_nt *nt, HANDLE parent, WCHAR *name, ULONG bytes, int as_dir,
                    HANDLE *out) {
  for (int attempt = 0; attempt < 4; attempt++) {
    int code = rm_open(nt, parent, name, bytes, as_dir, out);
    if (code == -ENOTDIR && as_dir) {
      as_dir = 0;
      continue;
    }
    if (code != 0) {
      return code;
    }
    int kind = rm_kind(*out);
    if (kind < 0) {
      CloseHandle(*out);
      return kind;
    }
    if (kind != 0) {
      return 2;
    }
    if (as_dir) {
      return 0;
    }
    // A directory opened without list access: reopen it listable.
    CloseHandle(*out);
    as_dir = 1;
  }
  return -EAGAIN;
}

// Empty the directory `root` (owned) and delete it. 0 or -errno.
static int rm_tree(const rm_nt *nt, HANDLE root) {
  size_t cap = 16;
  size_t depth = 0;
  rm_frame *stack = malloc(cap * sizeof *stack);
  char *buffer = malloc(RM_BUFFER);
  int code = 0;
  if (stack == NULL || buffer == NULL) {
    CloseHandle(root);
    free(stack);
    free(buffer);
    return -ENOMEM;
  }
  stack[depth++] = (rm_frame){root, 0};
  int restart = 1;
  while (depth > 0) {
    rm_frame *top = &stack[depth - 1];
    int cls = restart ? RM_ID_BOTH_DIRECTORY_RESTART_INFO : RM_ID_BOTH_DIRECTORY_INFO;
    if (!GetFileInformationByHandleEx(top->handle, (FILE_INFO_BY_HANDLE_CLASS)cls, buffer,
                                      RM_BUFFER)) {
      DWORD error = GetLastError();
      if (error != ERROR_NO_MORE_FILES) {
        code = -shiba_win_errno(error);
        goto out;
      }
      // Listed out: delete it, or list it again while it is not empty yet.
      error = rm_delete(top->handle);
      if (error == ERROR_DIR_NOT_EMPTY && ++top->tries < RM_RETRIES) {
        SwitchToThread();
        restart = 1;
        continue;
      }
      if (error != 0) {
        code = -shiba_win_errno(error);
        goto out;
      }
      CloseHandle(top->handle);
      depth--;
      restart = 1;
      continue;
    }
    int descended = 0;
    size_t offset = 0;
    for (;;) {
      FILE_ID_BOTH_DIR_INFO *entry = (FILE_ID_BOTH_DIR_INFO *)(buffer + offset);
      ULONG bytes = entry->FileNameLength;
      WCHAR *name = entry->FileName;
      int dot = bytes == 2 && name[0] == L'.';
      int dot_dot = bytes == 4 && name[0] == L'.' && name[1] == L'.';
      if (!dot && !dot_dot) {
        // A hint only: the handle decides.
        int hint = (entry->FileAttributes & FILE_ATTRIBUTE_DIRECTORY) &&
                   !(entry->FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT);
        HANDLE child;
        int kind = rm_child(nt, top->handle, name, bytes, hint, &child);
        if (kind < 0) {
          code = kind;
          goto out;
        }
        if (kind == 0) {
          if (depth == cap) {
            rm_frame *grown = realloc(stack, 2 * cap * sizeof *stack);
            if (grown == NULL) {
              CloseHandle(child);
              code = -ENOMEM;
              goto out;
            }
            stack = grown;
            cap *= 2;
          }
          stack[depth++] = (rm_frame){child, 0};
          descended = 1;
          break;
        }
        if (kind == 2) {
          DWORD error = rm_delete(child);
          CloseHandle(child);
          if (error != 0) {
            code = -shiba_win_errno(error);
            goto out;
          }
        }
      }
      if (entry->NextEntryOffset == 0) {
        break;
      }
      offset += entry->NextEntryOffset;
    }
    // After a descent the parent's buffer is stale: list it afresh on return.
    restart = descended;
  }
out:
  while (depth > 0) {
    CloseHandle(stack[--depth].handle);
  }
  free(stack);
  free(buffer);
  return code;
}

/// `fs::remove_dir_all` (rt.c returns 1 elsewhere): `path` and everything
/// under it, by handle. A link at `path` is deleted itself; anything else that
/// is not a directory is `-ENOTDIR`. 0 or -errno; never falls back to paths.
int shiba_rt_remove_tree(const char *path, size_t len) {
  if (memchr(path, 0, len) != NULL) {
    return -EINVAL;
  }
  rm_nt nt;
  if (!rm_nt_load(&nt)) {
    return -ENOSYS;
  }
  char *text = malloc(len + 1);
  if (text == NULL) {
    return -ENOMEM;
  }
  memcpy(text, path, len);
  text[len] = 0;
  wchar_t *wide = shiba_win_path(text);
  int saved = errno;
  free(text);
  if (wide == NULL) {
    return -saved;
  }
  HANDLE root = CreateFileW(wide, DELETE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                            SHARE_ALL, NULL, OPEN_EXISTING,
                            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, NULL);
  free(wide);
  if (root == INVALID_HANDLE_VALUE) {
    return -shiba_win_errno(GetLastError());
  }
  int kind = rm_kind(root);
  if (kind == 0) {
    return rm_tree(&nt, root);
  }
  int code = kind < 0 ? kind : -ENOTDIR;
  if (kind == 1) {
    DWORD error = rm_delete(root);
    code = error != 0 ? -shiba_win_errno(error) : 0;
  }
  CloseHandle(root);
  return code;
}
