// POSIX <sys/wait.h> on Win32: `waitpid` fails with ENOSYS
// (docs/windows.md).
#ifndef SHIBA_WIN_SYS_WAIT_H
#define SHIBA_WIN_SYS_WAIT_H

#include "shiba_win.h"

#define WNOHANG 1
#define WUNTRACED 2
#define WIFEXITED(status) (((status) & 0x7f) == 0)
#define WEXITSTATUS(status) (((status) >> 8) & 0xff)
#define WIFSIGNALED(status) (((status) & 0x7f) != 0 && ((status) & 0x7f) != 0x7f)
#define WTERMSIG(status) ((status) & 0x7f)

pid_t waitpid(pid_t pid, int *status, int options);

#endif
