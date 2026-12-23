// POSIX <sys/statvfs.h> on Win32: GetDiskFreeSpaceExW (win/fs.c). The fragment
// size is one byte, so block counts are byte counts.
#ifndef SHIBA_WIN_SYS_STATVFS_H
#define SHIBA_WIN_SYS_STATVFS_H

#include "shiba_win.h"

struct statvfs {
  unsigned long f_bsize;
  unsigned long f_frsize;
  unsigned long long f_blocks;
  unsigned long long f_bfree;
  unsigned long long f_bavail;
  unsigned long long f_files;
  unsigned long long f_ffree;
  unsigned long long f_favail;
  unsigned long f_fsid;
  unsigned long f_flag;
  unsigned long f_namemax;
};

int statvfs(const char *path, struct statvfs *out);

#endif
