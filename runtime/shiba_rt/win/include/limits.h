// UCRT's <limits.h> plus the POSIX limits it lacks.
#ifndef SHIBA_WIN_LIMITS_H
#define SHIBA_WIN_LIMITS_H

#include_next <limits.h>

#ifndef PATH_MAX
#define PATH_MAX 4096
#endif
#ifndef NAME_MAX
#define NAME_MAX 255
#endif
#ifndef SSIZE_MAX
#define SSIZE_MAX INT64_MAX
#endif

#endif
