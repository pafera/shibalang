// POSIX <spawn.h> on Win32: not implemented (docs/windows.md),
// so `posix_spawn` fails with ENOSYS.
#ifndef SHIBA_WIN_SPAWN_H
#define SHIBA_WIN_SPAWN_H

#include "shiba_win.h"

int posix_spawn(pid_t *pid, const char *path, const void *actions,
                const void *attr, char *const argv[], char *const envp[]);
int posix_spawnp(pid_t *pid, const char *file, const void *actions,
                 const void *attr, char *const argv[], char *const envp[]);

#endif
