// UCRT's <stdlib.h> plus the POSIX calls it lacks (docs/windows.md).
// Implemented in win/sys.c and win/fs.c.
#ifndef SHIBA_WIN_STDLIB_H
#define SHIBA_WIN_STDLIB_H

#include_next <stdlib.h>

#include "shiba_win.h"

// Environment variables with UTF-8 names and values.
int setenv(const char *name, const char *value, int overwrite);
int unsetenv(const char *name);
// `resolved` NULL: the result is malloc'd. Paths are UTF-8.
char *realpath(const char *path, char *resolved);
// Over-aligned memory `free` cannot release: `shiba_rt_free` consults
// `shiba_win_aligned_free` (see shiba_win.h).
int posix_memalign(void **out, size_t align, size_t size);

#endif
