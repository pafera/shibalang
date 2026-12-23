// `getrandom` and `getentropy` on BCryptGenRandom (win/sys.c).
#ifndef SHIBA_WIN_SYS_RANDOM_H
#define SHIBA_WIN_SYS_RANDOM_H

#include "shiba_win.h"

#define GRND_NONBLOCK 1
#define GRND_RANDOM 2

ssize_t getrandom(void *buffer, size_t len, unsigned int flags);
int getentropy(void *buffer, size_t len);

#endif
