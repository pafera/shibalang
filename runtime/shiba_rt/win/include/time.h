// UCRT's <time.h> plus the POSIX calls it lacks (docs/windows.md).
#ifndef SHIBA_WIN_TIME_H
#define SHIBA_WIN_TIME_H

#include_next <time.h>

#include "shiba_win.h"

int clock_gettime(clockid_t clock, struct timespec *now);
int clock_getres(clockid_t clock, struct timespec *res);
int nanosleep(const struct timespec *span, struct timespec *left);
struct tm *localtime_r(const time_t *when, struct tm *out);
struct tm *gmtime_r(const time_t *when, struct tm *out);

#endif
