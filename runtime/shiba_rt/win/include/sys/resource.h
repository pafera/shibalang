// POSIX <sys/resource.h> on Win32: limits are not adjustable; both calls fail
// with ENOSYS (win/sys.c).
#ifndef SHIBA_WIN_SYS_RESOURCE_H
#define SHIBA_WIN_SYS_RESOURCE_H

#include "shiba_win.h"

#define RLIMIT_CPU 0
#define RLIMIT_FSIZE 1
#define RLIMIT_DATA 2
#define RLIMIT_STACK 3
#define RLIMIT_CORE 4
#define RLIMIT_NOFILE 7
#define RLIMIT_AS 9
#define RLIMIT_NPROC 6
#define RLIM_INFINITY ((rlim_t)-1)

struct rlimit {
  rlim_t rlim_cur;
  rlim_t rlim_max;
};

int getrlimit(int resource, struct rlimit *limit);
int setrlimit(int resource, const struct rlimit *limit);

#endif
