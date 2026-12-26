// UCRT's <fcntl.h> plus the POSIX names it lacks (docs/windows.md).
// `open` always opens in binary mode and not inheritable (see win/fd.c).
#ifndef SHIBA_WIN_FCNTL_H
#define SHIBA_WIN_FCNTL_H

#include_next <fcntl.h>

#include "shiba_win.h"

#ifndef O_RDONLY
#define O_RDONLY _O_RDONLY
#define O_WRONLY _O_WRONLY
#define O_RDWR _O_RDWR
#define O_APPEND _O_APPEND
#define O_CREAT _O_CREAT
#define O_TRUNC _O_TRUNC
#define O_EXCL _O_EXCL
#endif

// Close-on-exec is "not inheritable", which is what every descriptor is.
#define O_CLOEXEC _O_NOINHERIT
// Accepted and ignored: pipes and files here are always blocking.
#define O_NONBLOCK 0x40000000
// `open` refuses a link with `ELOOP`. Not `O_NOFOLLOW`: that would turn on the
// `openat` code.
#define SHIBA_O_NOFOLLOW 0x20000000
// No `O_DIRECTORY`, `O_NOFOLLOW`, `AT_REMOVEDIR`: the runtime tests for them
// and reports "unsupported".

#define F_DUPFD 0
#define F_GETFD 1
#define F_SETFD 2
#define F_GETFL 3
#define F_SETFL 4
#define F_DUPFD_CLOEXEC 1030
#define FD_CLOEXEC 1

#define AT_FDCWD (-100)
#define AT_SYMLINK_NOFOLLOW 0x100

int open(const char *path, int flags, ...);
int fcntl(int fd, int cmd, ...);

#endif
