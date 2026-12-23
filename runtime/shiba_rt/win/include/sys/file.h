// POSIX <sys/file.h> on Win32: `flock` on LockFileEx (win/fs.c).
#ifndef SHIBA_WIN_SYS_FILE_H
#define SHIBA_WIN_SYS_FILE_H

#include "shiba_win.h"

#define LOCK_SH 1
#define LOCK_EX 2
#define LOCK_NB 4
#define LOCK_UN 8

int flock(int fd, int op);

#endif
