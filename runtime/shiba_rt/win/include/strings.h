// POSIX <strings.h> on Win32.
#ifndef SHIBA_WIN_STRINGS_H
#define SHIBA_WIN_STRINGS_H

#include <string.h>

static inline int strcasecmp(const char *a, const char *b) { return _stricmp(a, b); }
static inline int strncasecmp(const char *a, const char *b, size_t n) {
  return _strnicmp(a, b, n);
}

#endif
